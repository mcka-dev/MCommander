//! Virtual file system: local directories, the inside of archives, search
//! result lists ("feed to listbox"), Windows Network and directories on FTP/SFTP servers,
//! presented as one kind of listing.

use crate::archive::ArchiveIndex;
use crate::format::{self, ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_REPARSE, ATTR_SYSTEM};
use crate::win::wsl::WslLink;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

mod date_variable;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// A directory on a local or UNC file system.
    Fs(PathBuf),
    /// A directory reached through a link that Win32 cannot list by its original path.
    /// The target supplies files, and the original path and parent identify the route back.
    FsAlias { path: PathBuf, target: PathBuf, parent: Arc<Location> },
    /// A directory inside an archive. `inner` uses `/`, no leading or trailing slash.
    Archive { archive: PathBuf, inner: String },
    /// A flat list of search results.
    Results { title: String, items: Arc<Vec<PathBuf>>, origin: Option<Arc<Location>> },
    /// A Windows namespace folder. Its parsing name is not a filesystem path.
    Shell { title: String, name: String, parent: Option<Arc<Location>> },
    /// Windows Network, or the shared folders on a selected computer.
    Network(Option<String>),
    /// A read-only directory provided by an installed WFX plugin.
    Wfx { module: Arc<PathBuf>, title: Arc<str>, dir: String },
    /// A directory on an FTP/SFTP server; `path` is absolute and uses `/`.
    Remote { conn: Arc<crate::remote::Connection>, path: String },
}

impl Location {
    pub fn fs(p: impl Into<PathBuf>) -> Location {
        Location::Fs(normalize_dir(&p.into()))
    }

    pub fn provider_result(&self, path: &Path) -> Option<Location> {
        let Self::Results { origin: Some(origin), .. } = self else { return None; };
        let path = path.to_str()?.to_owned();
        match &**origin {
            Self::Archive { archive, .. } => Some(Self::Archive { archive: archive.clone(), inner: path }),
            Self::Remote { conn, .. } => Some(Self::Remote { conn: conn.clone(), path }),
            Self::Wfx {module,title,..}=>Some(Self::Wfx{module:module.clone(),title:title.clone(),dir:format!("{path}\\")}),
            _ => None,
        }
    }

    fn linux() -> Location {
        Location::Shell { title: "Linux".into(), name: crate::win::places::LINUX.into(), parent: None }
    }

    /// Path shown in the panel header and command-line prompt, e.g. `d:\Work\`.
    pub fn display(&self) -> String {
        match self {
            Location::Fs(p) => with_trailing_sep(&display_path(p)),
            Location::FsAlias { path, target, .. } => with_trailing_sep(&alias_display_path(path, target).to_string_lossy()),
            Location::Archive { archive, inner } => {
                let mut s = archive.to_string_lossy().into_owned();
                s.push('\\');
                if !inner.is_empty() {
                    s.push_str(&inner.replace('/', "\\"));
                    s.push('\\');
                }
                s
            }
            Location::Results { title, .. } => format!("{title}\\"),
            Location::Shell { title, parent, .. } => match parent {
                Some(up) => format!("{}{title}\\", up.display()),
                None => format!("{title}\\"),
            },
            Location::Network(None) => r"\\Network\".into(),
            Location::Network(Some(host)) => format!("\\\\{host}\\"),
            Location::Wfx { title, dir, .. } => format!(r"\\Network\{title}{dir}"),
            Location::Remote { conn, path } => format!("{}{}", conn.url_prefix(), if path.ends_with('/') { path.clone() } else { format!("{path}/") }),
        }
    }

    /// Short caption for folder tabs.
    pub fn caption(&self) -> String {
        match self {
            Location::Fs(p) => folder_caption(p),
            Location::FsAlias { path, target, .. } => folder_caption(alias_display_path(path, target)),
            Location::Archive { archive, inner } => match inner.rsplit('/').next() {
                Some(n) if !n.is_empty() => n.to_string(),
                _ => archive
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            },
            Location::Results { title, .. } | Location::Shell { title, .. } => title.clone(),
            Location::Network(host) => host.clone().unwrap_or_else(|| "Network".into()),
            Location::Wfx { title, dir, .. } => dir.trim_end_matches('\\').rsplit('\\')
                .next().filter(|name| !name.is_empty()).unwrap_or(title).to_owned(),
            Location::Remote { conn, path } => match crate::remote::split(path) {
                Some((_, name)) => name,
                None => conn.params.host.clone(),
            },
        }
    }

    pub fn fs_path(&self) -> Option<&Path> {
        match self {
            Location::Fs(p) | Location::FsAlias { target: p, .. } => Some(p),
            _ => None,
        }
    }

    /// Path entered by the user, including directory links along the route.
    pub fn logical_fs_path(&self) -> Option<&Path> {
        match self {
            Location::Fs(path) | Location::FsAlias { path, .. } => Some(path),
            _ => None,
        }
    }

    /// Path accepted by file operations that take an editable destination.
    pub fn transfer_path(&self) -> String {
        match self {
            Location::FsAlias { target, .. } => with_trailing_sep(&target.to_string_lossy()),
            _ => self.display(),
        }
    }

    /// Looks up a displayed alias segment for navigation or its context menu.
    pub fn fs_alias_at(&self, path: &Path) -> Option<&Location> {
        let mut current = self;
        while let Location::FsAlias { path: alias, target, parent } = current {
            if alias == path || alias_display_path(alias, target) == path {
                return Some(current);
            }
            current = parent;
        }
        None
    }

    fn fs_alias_child(&self, name: &str, target: PathBuf) -> Location {
        let Some(path) = self.logical_fs_path() else { return Location::fs(target) };
        let path = path.join(name);
        Location::FsAlias { path, target, parent: Arc::new(self.clone()) }
    }

    pub(crate) fn with_fs_target(&self, target: PathBuf) -> Option<Location> {
        match self {
            Location::Fs(path) => Some(Location::FsAlias { path: path.clone(), target, parent: Arc::new(self.parent()?.0) }),
            Location::FsAlias { path, parent, .. } => Some(Location::FsAlias { path: path.clone(), target, parent: parent.clone() }),
            _ => None,
        }
    }

    /// Rebuilds the logical parent chain when Win32 cannot open a saved WSL path.
    /// Called from the listing worker, since both UNC and WSL can block.
    pub fn resolve_wsl_alias(path: &Path) -> Option<Location> {
        let (host, share) = unc_parts(path.to_str()?)?;
        if !is_wsl_host(host) {
            return None;
        }
        let (distro, names) = share.split_once('\\')?;
        let mut loc = Location::fs(format!(r"\\{host}\{distro}\"));
        for name in names.split('\\').filter(|name| !name.is_empty()) {
            if matches!(name, "." | "..") || name.contains(':') {
                return None;
            }
            let dir = loc.fs_path()?;
            if dir.join(name).is_dir() {
                loc = loc.child_dir(name);
            } else {
                let WslLink::Directory(target) = crate::win::wsl::resolve_links(dir).remove(name)? else { return None };
                loc = loc.fs_alias_child(name, target);
            }
        }
        matches!(loc, Location::FsAlias { .. }).then_some(loc)
    }

    pub fn is_windows_network(&self) -> bool {
        matches!(self, Location::Network(_)) || self.fs_path().is_some_and(|p| display_path(p).starts_with(r"\\"))
    }

    /// The real directory backing this location (for archives: the folder
    /// containing the archive), used for the command line and free space.
    pub fn host_dir(&self) -> Option<PathBuf> {
        match self {
            Location::Fs(p) | Location::FsAlias { target: p, .. } => Some(p.clone()),
            Location::Archive { archive, .. } => archive.parent().map(Path::to_path_buf),
            Location::Results { .. } | Location::Shell { .. } | Location::Network(_) | Location::Wfx { .. } | Location::Remote { .. } => None,
        }
    }

    /// The server connection and directory of a remote location.
    pub fn remote(&self) -> Option<(&Arc<crate::remote::Connection>, &str)> {
        match self {
            Location::Remote { conn, path } => Some((conn, path)),
            _ => None,
        }
    }

    /// Drive letter (upper case) when the location is on a lettered drive.
    pub fn drive_letter(&self) -> Option<char> {
        let p = match self {
            Location::Fs(p) | Location::FsAlias { target: p, .. } => p.as_path(),
            Location::Archive { archive, .. } => archive.as_path(),
            _ => return None,
        };
        path_drive_letter(p)
    }

    /// The parent location and the name of the child we came from (to place
    /// the cursor on it after going up).
    pub fn parent(&self) -> Option<(Location, String)> {
        match self {
            Location::Fs(p) => {
                if let Some((host, share)) = unc_parts(&p.to_string_lossy())
                    && !share.is_empty() && !share.contains('\\')
                {
                    let parent = if is_wsl_host(host) { Self::linux() } else { Location::Network(Some(host.to_owned())) };
                    return Some((parent, share.to_owned()));
                }
                let parent = p.parent()?;
                let name = p.file_name()?.to_string_lossy().into_owned();
                Some((Location::Fs(normalize_dir(parent)), name))
            }
            Location::FsAlias { path, parent, .. } => {
                let name = path.file_name()?.to_string_lossy().into_owned();
                Some((parent.as_ref().clone(), name))
            }
            Location::Archive { archive, inner } => {
                if inner.is_empty() {
                    let parent = archive.parent()?;
                    let name = archive.file_name()?.to_string_lossy().into_owned();
                    Some((Location::Fs(normalize_dir(parent)), name))
                } else {
                    let (up, name) = match inner.rfind('/') {
                        Some(i) => (inner[..i].to_string(), inner[i + 1..].to_string()),
                        None => (String::new(), inner.clone()),
                    };
                    Some((Location::Archive { archive: archive.clone(), inner: up }, name))
                }
            }
            Location::Results { origin, .. } => origin.as_deref().map(|loc| (loc.clone(), String::new())),
            Location::Network(None) => None,
            Location::Shell { title, parent, .. } => Some((parent.as_deref()?.clone(), title.clone())),
            Location::Network(Some(host)) => Some((Location::Network(None), host.clone())),
            Location::Wfx { module, title, dir } => {
                if dir == "\\" {
                    return Some((Location::Network(None), title.to_string()));
                }
                let (parent, name) = dir.trim_end_matches('\\').rsplit_once('\\')?;
                Some((Location::Wfx { module: module.clone(), title: title.clone(), dir: format!("{parent}\\") }, name.to_owned()))
            }
            Location::Remote { conn, path } => {
                let (up, name) = crate::remote::split(path)?;
                Some((Location::Remote { conn: conn.clone(), path: up }, name))
            }
        }
    }

    pub fn root(&self) -> Location {
        match self {
            Location::Fs(p) => Location::Fs(root_of(p)),
            Location::FsAlias { target, parent, .. } => {
                if self.drive_letter().is_some() { Location::Fs(root_of(target)) } else { parent.root() }
            }
            Location::Archive { archive, .. } => Location::Fs(root_of(archive)),
            Location::Results { .. } => self.clone(),
            Location::Shell { parent, .. } => parent.as_ref().map_or_else(|| self.clone(), |p| p.root()),
            Location::Network(_) => Location::Network(None),
            Location::Wfx { module, title, .. } => Location::Wfx { module: module.clone(), title: title.clone(), dir: "\\".into() },
            Location::Remote { conn, .. } => Location::Remote { conn: conn.clone(), path: "/".into() },
        }
    }

    pub fn entry_dir(&self, entry: &FileEntry) -> Option<Location> {
        if !entry.is_dir || entry.is_parent {
            return None;
        }
        if let Some(WslLink::Directory(path)) = entry.wsl_link.as_deref() {
            return Some(self.fs_alias_child(&entry.name, path.clone()));
        }
        if let Some(target) = entry.navigation() {
            return Some(target.clone());
        }
        if let Some(path) = &entry.full_path {
            return self.provider_result(path).or_else(|| Some(Location::fs(path)));
        }
        (!matches!(self, Location::Shell { .. })).then(|| self.child_dir(&entry.name))
    }

    pub fn child_dir(&self, name: &str) -> Location {
        match self {
            Location::Fs(p) => Location::Fs(exact_child(p, name)),
            Location::FsAlias { target, .. } => self.fs_alias_child(name, exact_child(target, name)),
            Location::Archive { archive, inner } => Location::Archive {
                archive: archive.clone(),
                inner: if inner.is_empty() { name.to_string() } else { format!("{inner}/{name}") },
            },
            Location::Results { .. } | Location::Shell { .. } => self.clone(),
            Location::Network(None) => Location::Network(Some(name.to_owned())),
            Location::Network(Some(host)) => Location::fs(format!(r"\\{host}\{name}\")),
            Location::Wfx { module, title, dir } => Location::Wfx {
                module: module.clone(), title: title.clone(), dir: format!("{dir}{name}\\"),
            },
            Location::Remote { conn, path } => Location::Remote { conn: conn.clone(), path: crate::remote::join(path, name) },
        }
    }

    /// Resolves UNC computer names and paths typed from the Windows Network view.
    pub fn network_target(&self, input: &str) -> Option<Location> {
        let path = expand_env(input.trim_matches('"')).replace('/', "\\");
        let linux = matches!(self, Location::Shell { name, .. } if name == crate::win::places::LINUX);
        if let Some((host, child)) = unc_parts(&path) {
            if child.is_empty() {
                return Some(if is_wsl_host(host) { Self::linux() } else { Location::Network(Some(host.to_owned())) });
            }
            if matches!(self, Location::Network(_)) {
                return Some(Location::fs(clean_path(Path::new(&path))));
            }
        }
        if (!linux && !matches!(self, Location::Network(Some(_)))) || path.starts_with(r"\\") {
            return None;
        }
        let relative = Path::new(path.trim_start_matches('\\'));
        if matches!(relative.components().next(), Some(std::path::Component::Prefix(_))) {
            return None;
        }
        if relative == Path::new("..") {
            return Some(Location::Network(None));
        }
        // The share need not appear in the server listing to be opened by name.
        let relative = clean_path(relative);
        if relative.as_os_str().is_empty() {
            return Some(self.clone());
        }
        if linux {
            let host = crate::win::places::wsl_host();
            return Some(Location::fs(format!(r"\\{host}\{}", relative.to_string_lossy())));
        }
        Some(self.child_dir(&relative.to_string_lossy()))
    }

    /// Full path of a child entry on disk (not valid inside archives).
    pub fn child_path(&self, entry: &FileEntry) -> Option<PathBuf> {
        if matches!(self, Self::Results { origin: Some(_), .. }) {
            return None;
        }
        if let Some(p) = &entry.full_path {
            return Some(exact_path(p.clone()));
        }
        self.fs_path().map(|p| exact_child(p, &entry.name))
    }

    /// Path inside the archive for an entry in this archive location.
    pub fn inner_path(&self, name: &str) -> Option<String> {
        match self {
            Location::Archive { inner, .. } if inner.is_empty() => Some(name.to_string()),
            Location::Archive { inner, .. } => Some(format!("{inner}/{name}")),
            _ => None,
        }
    }
}

pub(crate) fn path_drive_letter(path: &Path) -> Option<char> {
    use std::path::{Component, Prefix};
    match path.components().next()? {
        Component::Prefix(prefix) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter.to_ascii_uppercase() as char),
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn is_wsl_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("wsl.localhost") || host.eq_ignore_ascii_case("wsl$")
}

fn dos_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    ["CON", "NUL", "PRN", "AUX", "CONIN$", "CONOUT$"].iter().any(|alias| stem.eq_ignore_ascii_case(alias))
        || stem.split_at_checked(3).is_some_and(|(prefix, digit)|
            (prefix.eq_ignore_ascii_case("COM") || prefix.eq_ignore_ascii_case("LPT"))
                && matches!(digit, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

fn needs_exact_name(name: &str) -> bool {
    name.ends_with(['.', ' ']) || dos_device(name)
}

pub(crate) const NO_RECYCLE_EXACT: &str =
    "Windows cannot safely recycle this name. Nothing was deleted. Use Shift+F8 to delete permanently.";

pub(crate) fn needs_exact_path(path: &Path) -> bool {
    path.components().any(|c| matches!(c, std::path::Component::Normal(name) if name.to_str().is_some_and(needs_exact_name)))
}

// Only prefix absolute filesystem paths. Never canonicalize through a link or a DOS alias.
pub(crate) fn exact_path(path: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else { return path };
    if !path.is_absolute() || !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..)) || !needs_exact_path(&path) {
        return path;
    }
    let mut exact = std::ffi::OsString::from(r"\\?\");
    if let Prefix::UNC(host, share) = prefix.kind() {
        exact.push(r"UNC\");
        exact.push(host);
        exact.push(r"\");
        exact.push(share);
        for component in path.components().skip(2) {
            exact.push(r"\");
            exact.push(component);
        }
    } else {
        exact.push(path);
    }
    exact.into()
}

fn exact_child(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    if needs_exact_name(name) { exact_path(path) } else { path }
}

pub(crate) fn display_path(path: &Path) -> std::borrow::Cow<'_, str> {
    match path.to_str() {
        Some(s) if let Some(share) = s.strip_prefix(r"\\?\UNC\") => format!(r"\\{share}").into(),
        Some(s) => s.strip_prefix(r"\\?\").unwrap_or(s).into(),
        None => path.to_string_lossy(),
    }
}

/// A single Windows file name, without a path prefix or DOS device alias.
pub(crate) fn valid_file_name(name: &str) -> bool {
    !needs_exact_name(name) && !name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        && !name.chars().any(|ch| ch < ' ') && matches!(Path::new(name).components().next(), Some(std::path::Component::Normal(_)))
}

/// Splits a UNC path into a computer name and the part below that computer.
pub fn unc_parts(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix(r"\\")?.trim_matches('\\');
    let (host, child) = rest.split_once('\\').unwrap_or((rest, ""));
    (!host.is_empty() && !matches!(host, "?" | "." | "..")).then_some((host, child))
}

fn alias_display_path<'a>(path: &'a Path, target: &'a Path) -> &'a Path {
    // Keep WSL's virtual route visible. Windows junctions display the resolved directory.
    if path.to_str().and_then(unc_parts).is_some() { path } else { target }
}

fn folder_caption(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().trim_end_matches('\\').to_owned()
}

fn with_trailing_sep(s: &str) -> String {
    if s.ends_with('\\') || s.ends_with('/') {
        s.to_string()
    } else {
        format!("{s}\\")
    }
}

/// Keep the verbatim prefix only where Win32 would reinterpret a component.
pub fn normalize_dir(p: &Path) -> PathBuf {
    let mut s = display_path(p).replace('/', "\\");
    while s.len() > 3 && s.ends_with('\\') && !is_unc_root(&s) {
        s.pop();
    }
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    exact_path(PathBuf::from(s))
}

fn is_unc_root(s: &str) -> bool {
    // "\\server\share\" keeps its trailing separator.
    s.starts_with(r"\\") && s.trim_end_matches('\\').matches('\\').count() <= 3
}

pub fn root_of(p: &Path) -> PathBuf {
    p.ancestors().last().map(normalize_dir).unwrap_or_else(|| p.to_path_buf())
}

#[derive(Clone, Debug)]
pub struct ShellTarget {
    pub navigation: Option<Location>,
    pub id: Option<crate::win::places::ShellId>,
    /// For display only. Never use an original path as the target of a Recycle Bin operation.
    pub original_path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectorySize {
    Complete(u64),
    Partial(u64),
    Unavailable,
}

#[derive(Clone, Debug)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_parent: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub created: Option<SystemTime>,
    pub attrs: u32,
    pub selected: crate::panel::Mark,
    /// None means this folder has not been scanned in the panel.
    pub dir_size: Option<DirectorySize>,
    /// Set for entries that live elsewhere (search results, branch view).
    pub full_path: Option<PathBuf>,
    /// Shell targets are never filesystem operation sources.
    pub shell: Option<Arc<ShellTarget>>,
    /// Resolved for navigation and viewing. File operations still use the link path.
    pub wsl_link: Option<Arc<WslLink>>,
    /// Name shown in branch view (relative path); defaults to `name`.
    pub display: Option<String>,
    /// Unix permission bits of entries on SFTP/FTP servers.
    pub mode: Option<u32>,
}

impl FileEntry {
    pub fn navigation(&self) -> Option<&Location> {
        self.shell.as_ref()?.navigation.as_ref()
    }

    pub fn shell_id(&self) -> Option<&crate::win::places::ShellId> {
        self.shell.as_ref()?.id.as_ref()
    }

    pub fn parent_entry(modified: Option<SystemTime>, attrs: u32) -> FileEntry {
        FileEntry {
            name: "..".into(),
            is_dir: true,
            is_parent: true,
            size: 0,
            modified,
            created: None,
            attrs,
            selected: Default::default(),
            dir_size: None,
            shell: None,
            wsl_link: None,
            full_path: None,
            display: None,
            mode: None,
        }
    }

    /// Attribute column text: Windows attributes, or `rwxr-xr-x` on servers.
    pub fn attr_text(&self) -> String {
        match self.mode {
            Some(m) => crate::remote::mode_string(m),
            None => format::attr_string(self.attrs),
        }
    }

    pub fn ext(&self) -> &str {
        format::split_ext(&self.name, self.is_dir).1
    }

    pub fn name_shown(&self) -> &str {
        self.display.as_deref().unwrap_or(&self.name)
    }

    pub fn is_hidden(&self) -> bool {
        self.attrs & (ATTR_HIDDEN | ATTR_SYSTEM) != 0
    }

    pub fn is_link(&self) -> bool {
        self.attrs & ATTR_REPARSE != 0
    }

    /// Size used for sorting and totals: files' size, directories' computed size.
    pub fn effective_size(&self) -> u64 {
        if !self.is_dir { return self.size; }
        match self.dir_size {
            Some(DirectorySize::Complete(n) | DirectorySize::Partial(n)) => n,
            _ => 0,
        }
    }

    pub fn incomplete_size(&self) -> bool {
        matches!(self.dir_size, Some(DirectorySize::Partial(_) | DirectorySize::Unavailable))
    }

    pub fn size_text(&self, format: impl FnOnce(u64) -> String) -> String {
        if !self.is_dir { return format(self.size); }
        match self.dir_size {
            None => "<DIR>".into(),
            Some(DirectorySize::Unavailable) => "?".into(),
            Some(DirectorySize::Partial(n)) => format(n) + "+",
            Some(DirectorySize::Complete(n)) => format(n),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Ext,
    Size,
    Date,
    Attr,
    Unsorted,
    Created,
}

impl SortColumn {
    pub fn from_index(i: i64) -> SortColumn {
        match i {
            1 => SortColumn::Ext,
            2 => SortColumn::Size,
            3 => SortColumn::Date,
            4 => SortColumn::Attr,
            5 => SortColumn::Unsorted,
            6 => SortColumn::Created,
            _ => SortColumn::Name,
        }
    }

    pub fn index(self) -> i64 {
        match self {
            SortColumn::Name => 0,
            SortColumn::Ext => 1,
            SortColumn::Size => 2,
            SortColumn::Date => 3,
            SortColumn::Attr => 4,
            SortColumn::Unsorted => 5,
            SortColumn::Created => 6,
        }
    }

    pub(crate) fn descending(self) -> bool {
        matches!(self, Self::Size | Self::Date | Self::Created)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortSpec {
    pub column: SortColumn,
    /// Reversed relative to the column's natural direction
    /// (names ascending; size and date largest/newest first).
    pub reverse: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        SortSpec { column: SortColumn::Name, reverse: false }
    }
}

/// Sorts like TC: `..` first, directories before files, directories by name
/// unless sorting by date/size.
#[cfg(test)]
pub fn sort_entries(entries: &mut [FileEntry], spec: SortSpec) {
    sort_with_secondary(entries, spec, &[], DirectorySort::default());
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum DirectorySort {
    Name,
    #[default]
    Panel,
    PanelWithExtension,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SortOrder {
    pub primary: SortSpec,
    pub secondary: Vec<SortSpec>,
    pub directories: DirectorySort,
}

impl SortOrder {
    pub(crate) fn indices(&self, entries: &[FileEntry], original: Option<Vec<u32>>, previous: Option<SortSpec>) -> Option<Vec<u32>> {
        let compare = comparator(self.primary, &self.secondary, self.directories);
        if let Some(mut order) = original {
            let by_index = |&a: &u32, &b: &u32| compare(&entries[a as usize], &entries[b as usize]);
            if self.secondary.is_empty() && previous == Some(SortSpec { reverse: !self.primary.reverse, ..self.primary }) {
                // Only files reverse uniformly. Keep directories first and ties stable.
                let dirs = order.partition_point(|&i| entries[i as usize].is_dir);
                order[..dirs].sort_by(by_index);
                let files = &mut order[dirs..];
                files.reverse();
                for group in files.chunk_by_mut(|&a, &b| {
                    let (a, b) = (&entries[a as usize], &entries[b as usize]);
                    a.name_shown() == b.name_shown() && compare(a, b).is_eq()
                }) {
                    group.reverse();
                }
            } else {
                order.sort_by(by_index);
            }
            return Some(order);
        }
        sorted_indices(entries, compare)
    }

    pub(crate) fn sort(&self, entries: &mut [FileEntry]) {
        sort_with_secondary(entries, self.primary, &self.secondary, self.directories);
    }

    pub(crate) fn keeps_file_order(&self) -> bool {
        self.primary.column == SortColumn::Unsorted
    }
}

impl DirectorySort {
    pub fn read(ini: &crate::ini::Ini, current: Self) -> Self {
        let section = "Configuration";
        if ini.get_bool(section, "SortDirsByName", current == Self::Name) {
            Self::Name
        } else if ini.get_bool(section, "SortDirExt", current == Self::PanelWithExtension) {
            Self::PanelWithExtension
        } else {
            Self::Panel
        }
    }

    pub fn write(self, ini: &mut crate::ini::Ini) {
        ini.set("Configuration", "SortDirsByName", u8::from(self == Self::Name));
        ini.set("Configuration", "SortDirExt", u8::from(self == Self::PanelWithExtension));
    }
}

pub(crate) const LARGE_LIST: usize = 32_768;

pub(crate) fn sort_with_secondary(entries: &mut [FileEntry], spec: SortSpec, secondary: &[SortSpec], directories: DirectorySort) {
    if spec.column == SortColumn::Unsorted && directories != DirectorySort::Name {
        return;
    }
    let compare = comparator(spec, secondary, directories);
    if entries.len() < LARGE_LIST || entries.len() > u32::MAX as usize {
        entries.sort_by(compare);
    } else if let Some(order) = sorted_indices(entries, compare) {
        apply_indices(entries, order);
    }
}

fn comparator(spec: SortSpec, secondary: &[SortSpec], directories: DirectorySort) -> impl Fn(&FileEntry, &FileEntry) -> std::cmp::Ordering + '_ {
    use std::cmp::Ordering;
    let by_name = |a: &FileEntry, b: &FileEntry| format::natural_cmp(a.name_shown(), b.name_shown());
    move |a: &FileEntry, b: &FileEntry| {
        if a.is_parent != b.is_parent {
            return if a.is_parent { Ordering::Less } else { Ordering::Greater };
        }
        if a.is_dir != b.is_dir {
            return if a.is_dir { Ordering::Less } else { Ordering::Greater };
        }
        if a.is_dir && directories == DirectorySort::Name {
            return by_name(a, b);
        }
        if spec.column == SortColumn::Unsorted {
            return Ordering::Equal;
        }
        for key in std::iter::once(&spec).chain(secondary) {
            let ord = match key.column {
                SortColumn::Name => by_name(a, b),
                SortColumn::Ext if a.is_dir && directories == DirectorySort::PanelWithExtension =>
                    format::natural_cmp(format::split_ext(&a.name, false).1, format::split_ext(&b.name, false).1),
                SortColumn::Ext if a.is_dir => by_name(a, b),
                SortColumn::Ext => {
                    let (left, right) = (a.ext(), b.ext());
                    if left == right { Ordering::Equal } else { format::natural_cmp(left, right) }
                }
                SortColumn::Size if a.is_dir && a.dir_size.is_none() && b.dir_size.is_none() => by_name(a, b),
                SortColumn::Size => b.effective_size().cmp(&a.effective_size()),
                SortColumn::Date => b.modified.cmp(&a.modified),
                SortColumn::Created => b.created.cmp(&a.created),
                SortColumn::Attr if a.mode.is_none() && b.mode.is_none() =>
                    format::attr_chars(a.attrs).cmp(&format::attr_chars(b.attrs)),
                SortColumn::Attr => a.attr_text().cmp(&b.attr_text()),
                SortColumn::Unsorted => Ordering::Equal,
            };
            if ord != Ordering::Equal { return if key.reverse { ord.reverse() } else { ord }; }
        }
        let ord = by_name(a, b);
        if spec.reverse { ord.reverse() } else { ord }
    }
}

fn sorted_indices<T>(entries: &[T], compare: impl Fn(&T, &T) -> std::cmp::Ordering) -> Option<Vec<u32>> {
    if entries.is_sorted_by(|left, right| !compare(left, right).is_gt()) { return None; }
    // Move indices through the comparison sort, then move each record at most
    // once into its final place. The original index preserves stable ties.
    let mut order: Vec<_> = (0..entries.len() as u32).collect();
    order.sort_unstable_by(|&a, &b| compare(&entries[a as usize], &entries[b as usize]).then_with(|| a.cmp(&b)));
    Some(order)
}

pub(crate) fn apply_indices<T>(entries: &mut [T], mut order: Vec<u32>) {
    assert_eq!(entries.len(), order.len());
    for start in 0..order.len() {
        let mut current = start;
        loop {
            let next = order[current] as usize;
            order[current] = current as u32;
            if next == start {
                break;
            }
            entries.swap(current, next);
            current = next;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ListOptions {
    pub show_hidden: bool,
    pub show_system: bool,
    pub show_parent_in_root: bool,
}

impl ListOptions {
    pub fn shows(self, attrs: u32) -> bool {
        // Windows often sets both bits on system files. System controls that group.
        if attrs & ATTR_SYSTEM != 0 {
            self.show_system
        } else {
            attrs & ATTR_HIDDEN == 0 || self.show_hidden
        }
    }
}

/// Reads a filesystem directory, including metadata for the parent row.
pub fn list_fs(dir: &Path, opts: ListOptions) -> std::io::Result<Vec<FileEntry>> {
    let mut scan = FsRead::open(dir, opts)?;
    scan.read_batch(usize::MAX);
    Ok(scan.finish(dir))
}

/// A local enumeration can move to a worker without reopening the directory.
pub(crate) struct FsRead {
    input: std::fs::ReadDir,
    entries: Vec<FileEntry>,
    opts: ListOptions,
}

impl FsRead {
    pub(crate) fn open(dir: &Path, opts: ListOptions) -> std::io::Result<Self> {
        let input = std::fs::read_dir(dir)?;
        let mut entries = Vec::new();
        if let Some(parent) = parent_row(dir, opts) {
            entries.push(parent);
        }
        Ok(Self { input, entries, opts })
    }

    pub(crate) fn read_batch(&mut self, count: usize) -> bool {
        use std::os::windows::fs::MetadataExt;
        // Charge even invisible files to the foreground budget.
        for _ in 0..count {
            let Some(result) = self.input.next() else { return true };
            if let Ok(entry) = result && let Ok(meta) = entry.metadata()
                && self.opts.shows(meta.file_attributes())
            {
                self.entries.push(fs_entry(&entry, &meta));
            }
        }
        false
    }

    pub(crate) fn finish(mut self, dir: &Path) -> Vec<FileEntry> {
        resolve_links(dir, &mut self.entries);
        self.entries
    }
}

fn parent_row(dir: &Path, opts: ListOptions) -> Option<FileEntry> {
    use std::os::windows::fs::MetadataExt;
    let is_unc_share = unc_parts(&dir.to_string_lossy()).is_some_and(|(_, share)| !share.is_empty() && !share.contains('\\'));
    let is_root = dir.parent().is_none() && !is_unc_share;
    if !is_root || opts.show_parent_in_root {
        let meta = dir.parent().filter(|_| !is_unc_share).and_then(|path| path.symlink_metadata().ok());
        return Some(FileEntry::parent_entry(
            meta.as_ref().and_then(|m| m.modified().ok()),
            meta.map(|m| m.file_attributes()).unwrap_or(ATTR_DIRECTORY),
        ));
    }
    None
}

fn resolve_links(dir: &Path, out: &mut [FileEntry]) {
    if out.iter().any(|entry| !entry.is_parent && entry.is_link()) {
        let mut links = crate::win::wsl::resolve_links(dir);
        for entry in out {
            if !entry.is_parent && entry.is_link() && let Some(link) = links.remove(&entry.name) {
                entry.is_dir = matches!(link, WslLink::Directory(_));
                if entry.is_dir {
                    entry.size = 0;
                }
                entry.wsl_link = Some(Arc::new(link));
            }
        }
    }
}

fn fs_entry(entry: &std::fs::DirEntry, meta: &std::fs::Metadata) -> FileEntry {
    use std::os::windows::fs::MetadataExt;
    let attrs = meta.file_attributes();
    let is_dir = attrs & ATTR_DIRECTORY != 0;
    FileEntry {
        name: entry.file_name().to_string_lossy().into_owned(),
        is_dir,
        is_parent: false,
        size: if is_dir { 0 } else { meta.file_size() },
        modified: meta.modified().ok(),
        created: meta.created().ok(),
        attrs,
        selected: Default::default(),
        dir_size: None,
        shell: None,
        wsl_link: None,
        full_path: None,
        display: None,
        mode: None,
    }
}

/// Lists an archive directory from a cached index.
pub fn list_archive(index: &ArchiveIndex, inner: &str) -> Vec<FileEntry> {
    let mut out = vec![FileEntry::parent_entry(index.modified, ATTR_DIRECTORY)];
    out.extend(index.children(inner));
    out
}

/// Lists search results as entries with absolute paths.
pub fn list_results(items: &[PathBuf]) -> Vec<FileEntry> {
    use std::os::windows::fs::MetadataExt;
    items
        .iter()
        .filter_map(|p| {
            let meta = std::fs::symlink_metadata(p).ok()?;
            let attrs = meta.file_attributes();
            let is_dir = attrs & ATTR_DIRECTORY != 0;
            Some(FileEntry {
                name: p.file_name()?.to_string_lossy().into_owned(),
                is_dir,
                is_parent: false,
                size: if is_dir { 0 } else { meta.file_size() },
                modified: meta.modified().ok(),
                created: meta.created().ok(),
                attrs,
                selected: Default::default(),
                dir_size: None,
                shell: None,
                wsl_link: None,
                full_path: Some(p.clone()),
                display: Some(p.to_string_lossy().into_owned()),
                mode: None,
            })
        })
        .collect()
}

/// Recursively lists all files below `dir` (branch view, Ctrl+B).
pub fn list_branch(dir: &Path, opts: ListOptions, limit: usize, cancel: &std::sync::atomic::AtomicBool) -> (Vec<FileEntry>, bool) {
    walk_branch(dir, vec![dir.to_owned()], Vec::new(), opts, limit, cancel, false)
}

pub(crate) fn list_comparison_tree(
    dir: &Path, opts: ListOptions, cancel: &std::sync::atomic::AtomicBool,
) -> (Vec<FileEntry>, bool) {
    walk_branch(dir, vec![dir.to_owned()], Vec::new(), opts, 200_000, cancel, true)
}

pub(crate) fn list_selected_branch(
    dir: &Path, selected: &[FileEntry], opts: ListOptions, limit: usize, cancel: &std::sync::atomic::AtomicBool,
) -> (Vec<FileEntry>, bool) {
    use std::os::windows::fs::MetadataExt;
    use std::sync::atomic::Ordering;
    let mut roots = Vec::new();
    let mut files = std::collections::HashSet::new();
    let mut incomplete = false;
    for entry in selected {
        let path = dir.join(&entry.name);
        if path.parent() != Some(dir) { continue; }
        if entry.is_dir {
            match path.symlink_metadata() {
                Ok(meta) if meta.is_dir() && !crate::safe_output::is_reparse(&meta) => roots.push(path),
                Ok(_) => {}
                Err(_) => incomplete = true,
            }
        } else {
            files.insert(path);
        }
    }
    let mut found = Vec::new();
    if !files.is_empty() {
        match std::fs::read_dir(dir) {
            Ok(entries) => for entry in entries {
                if cancel.load(Ordering::Relaxed) { return (found, true); }
                let Ok(entry) = entry else { incomplete = true; continue; };
                let path = entry.path();
                if !files.remove(&path) { continue; }
                let Ok(info) = entry.metadata() else { incomplete = true; continue; };
                if info.is_dir() || !opts.shows(info.file_attributes()) { continue; }
                if found.len() >= limit { return (found, true); }
                let mut row = fs_entry(&entry, &info);
                row.full_path = Some(path);
                found.push(row);
                if files.is_empty() { break; }
            },
            Err(_) => incomplete = true,
        }
    }
    let (found, limited) = walk_branch(dir, roots, found, opts, limit, cancel, false);
    (found, incomplete || limited)
}

fn walk_branch(
    dir: &Path, mut stack: Vec<PathBuf>, mut out: Vec<FileEntry>, opts: ListOptions,
    limit: usize, cancel: &std::sync::atomic::AtomicBool, include_dirs: bool,
) -> (Vec<FileEntry>, bool) {
    use std::os::windows::fs::MetadataExt;
    use std::sync::atomic::Ordering;
    let mut incomplete = false;
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return (out, true);
        }
        let Ok(list) = std::fs::read_dir(&d) else {
            incomplete = true;
            continue;
        };
        let mut links = None;
        for entry in list {
            if cancel.load(Ordering::Relaxed) {
                return (out, true);
            }
            let Ok(entry) = entry else { incomplete = true; continue; };
            let Ok(meta) = entry.metadata() else { incomplete = true; continue; };
            if !opts.shows(meta.file_attributes()) {
                continue;
            }
            let mut e = fs_entry(&entry, &meta);
            if e.is_link()
                && let Some(link) = links.get_or_insert_with(|| crate::win::wsl::resolve_links(&d)).remove(&e.name)
            {
                e.is_dir = matches!(link, WslLink::Directory(_));
                e.wsl_link = Some(Arc::new(link));
            }
            let full = entry.path();
            if e.is_dir {
                if !e.is_link() {
                    stack.push(full.clone());
                }
                if !include_dirs { continue; }
            }
            if out.len() >= limit {
                return (out, true);
            }
            let rel = full.strip_prefix(dir).unwrap_or(&full).to_string_lossy().into_owned();
            e.display = Some(rel);
            e.full_path = Some(full);
            out.push(e);
        }
    }
    (out, incomplete)
}

#[cfg(test)]
#[test]
fn branch_listing_marks_limits_and_cancellation_and_retains_relative_paths() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("nested");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("one"), "").unwrap();
    std::fs::write(sub.join("two"), "").unwrap();
    let opts = ListOptions::default();
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let (all, incomplete) = list_branch(dir.path(), opts, 2, &cancel);
    assert_eq!(all.len(), 2);
    assert!(!incomplete);
    assert!(all.iter().all(|e| e.display.as_deref().is_some_and(|p| p.starts_with("nested\\"))));
    let (partial, incomplete) = list_branch(dir.path(), opts, 1, &cancel);
    assert_eq!(partial.len(), 1);
    assert!(incomplete);
    cancel.store(true, std::sync::atomic::Ordering::Relaxed);
    let (cancelled, incomplete) = list_branch(dir.path(), opts, 2, &cancel);
    assert!(cancelled.is_empty() && incomplete);
}

#[derive(Default, Debug)]
pub struct OccupiedSpace {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    pub source: Option<u64>,
    pub target: Option<u64>,
    pub denied: u64,
    pub links: u64,
    pub errors: u64,
    pub cancelled: bool,
}

impl OccupiedSpace {
    pub fn incomplete(&self) -> bool {
        self.denied != 0 || self.links != 0 || self.errors != 0 || self.cancelled
    }

    fn read<T>(&mut self, result: std::io::Result<T>) -> Option<T> {
        match result {
            Ok(value) => return Some(value),
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => self.denied += 1,
            Err(_) => self.errors += 1,
        }
        None
    }

    fn add_allocation(&mut self, size: u64, source: Option<u64>, target: Option<u64>) {
        let add = |total: Option<u64>, cluster: Option<u64>| {
            let unit = cluster?;
            total?.checked_add(size.div_ceil(unit).checked_mul(unit)?)
        };
        self.source = add(self.source, source);
        self.target = add(self.target, target);
    }
}

pub fn occupied_space(paths: &[PathBuf], target: Option<&Path>, cancel: &std::sync::atomic::AtomicBool, ignored: &crate::ignore_list::IgnoreList) -> OccupiedSpace {
    use std::os::windows::fs::MetadataExt;
    use std::sync::atomic::Ordering;

    let target_unit = target.and_then(crate::win::cluster_size);
    let mut total = OccupiedSpace { source: Some(0), target: target_unit.map(|_| 0), ..Default::default() };
    let mut previous = None;
    let mut unit = None;
    for path in paths {
        if cancel.load(Ordering::Relaxed) {
            total.cancelled = true;
            break;
        }
        let Some(meta) = total.read(path.symlink_metadata()) else {
            continue;
        };
        let attrs = meta.file_attributes();
        let directory = attrs & ATTR_DIRECTORY != 0;
        if (directory && attrs & ATTR_REPARSE != 0) || meta.file_type().is_symlink() {
            total.dirs += u64::from(directory);
            total.links += 1;
            continue;
        }
        let dir = if directory { path.as_path() } else { path.parent().unwrap_or(path) };
        if previous != Some(dir) {
            unit = crate::win::cluster_size(dir);
            previous = Some(dir);
        }
        if directory {
            total.dirs += 1;
            scan_dir_size(path, cancel, ScanMode::Occupied(unit, target_unit), ignored, &mut total);
        } else {
            total.bytes = total.bytes.saturating_add(meta.len());
            total.files += 1;
            total.add_allocation(meta.len(), unit, target_unit);
        }
    }
    total
}

/// Total size and counts of a directory tree; stops early when `cancel` is set.
pub fn dir_size(dir: &Path, cancel: &std::sync::atomic::AtomicBool, ignored: &crate::ignore_list::IgnoreList) -> (u64, u64, u64) {
    let mut scan = OccupiedSpace::default();
    scan_dir_size(dir, cancel, ScanMode::Preview, ignored, &mut scan);
    (scan.bytes, scan.files, scan.dirs)
}

pub fn directory_bytes(dir: &Path, cancel: &std::sync::atomic::AtomicBool, ignored: &crate::ignore_list::IgnoreList) -> std::io::Result<DirectorySize> {
    let mut scan = OccupiedSpace::default();
    scan_dir_size(dir, cancel, ScanMode::Panel, ignored, &mut scan);
    if scan.cancelled || cancel.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(std::io::ErrorKind::Interrupted.into());
    }
    Ok(if !scan.incomplete() {
        DirectorySize::Complete(scan.bytes)
    } else if scan.files == 0 {
        DirectorySize::Unavailable
    } else {
        DirectorySize::Partial(scan.bytes)
    })
}

enum ScanMode {
    Preview,
    Panel,
    Occupied(Option<u64>, Option<u64>),
}

fn scan_dir_size(dir: &Path, cancel: &std::sync::atomic::AtomicBool, mode: ScanMode, ignored: &crate::ignore_list::IgnoreList, scan: &mut OccupiedSpace) {
    use std::os::windows::fs::MetadataExt;
    use std::sync::atomic::Ordering;

    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            scan.cancelled = true;
            return;
        }
        let Some(rd) = scan.read(std::fs::read_dir(&d)) else { continue };
        for item in rd {
            if cancel.load(Ordering::Relaxed) {
                scan.cancelled = true;
                return;
            }
            let Some(e) = scan.read(item) else { continue };
            let Some(m) = scan.read(e.metadata()) else { continue };
            let attrs = m.file_attributes();
            let is_dir = attrs & ATTR_DIRECTORY != 0;
            if !ignored.is_empty() && ignored.hides_below(&e.path(), is_dir, Some(&d)) {
                continue;
            }
            if is_dir {
                scan.dirs += 1;
                if attrs & ATTR_REPARSE == 0 {
                    stack.push(e.path());
                } else {
                    scan.links += 1;
                }
            } else if matches!(mode, ScanMode::Preview) || !m.file_type().is_symlink() {
                scan.files += 1;
                scan.bytes = scan.bytes.saturating_add(m.file_size());
                if let ScanMode::Occupied(source, target) = mode {
                    scan.add_allocation(m.file_size(), source, target);
                }
            } else {
                scan.links += 1;
            }
        }
    }
}

fn unquote(input: &str) -> &str {
    let trimmed = input.trim();
    trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(input)
}

/// Resolve a path without trimming characters from its first or last component.
pub fn resolve_input_path(base: &Path, input: &str) -> PathBuf {
    let expanded = expand_env(unquote(input));
    let s = expanded.replace('/', "\\");
    if s.is_empty() {
        return base.to_path_buf();
    }
    if s == "\\" {
        return root_of(base);
    }
    let p = if s.len() == 2 && s.ends_with(':') {
        PathBuf::from(format!("{s}\\"))
    } else if s.starts_with('\\') && !s.starts_with("\\\\") {
        root_of(base).join(&s[1..])
    } else {
        base.join(&s)
    };
    clean_path(&p)
}

/// A wildcard in the last component is a file filter. An empty path
/// means the current tab, including virtual folders and search results.
pub fn split_path_mask(input: &str) -> (&str, Option<&str>) {
    let s = unquote(input);
    let last = s.rfind(['\\', '/']).map_or(0, |i| i + 1);
    let tail = s[last..].trim();
    if tail.contains(['*', '?', '|']) {
        (&s[..last], Some(tail))
    } else {
        (s, None)
    }
}

/// Only a standalone first component is shorthand for the Windows profile.
pub fn profile_path(input: &str) -> Option<Result<PathBuf, &'static str>> {
    let tail = unquote(input).strip_prefix('~')?;
    if !tail.is_empty() && !tail.starts_with(['\\', '/']) {
        return None;
    }
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from).filter(|p| p.is_absolute());
    Some(home.map(|p| resolve_input_path(&p, tail.trim_start_matches(['\\', '/'])))
        .ok_or("Could not locate the Windows user profile."))
}

/// Splits a path that leads into an archive (`d:\x\a.zip\sub`) into the
/// archive file and the folder inside it (`sub`, empty for the root).
pub fn split_archive_path(p: &Path) -> Option<(PathBuf, String)> {
    let archive = p.ancestors().find(|a| a.is_file())?;
    if !crate::archive::is_archive_name(&archive.to_string_lossy()) {
        return None;
    }
    let inner = p.strip_prefix(archive).ok()?.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    Some((archive.to_path_buf(), inner))
}

/// Lexically resolves `.` and `..` components.
pub fn clean_path(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    normalize_dir(&out)
}

/// Expands `%VAR%` references.
pub fn expand_env(s: &str) -> String {
    expand_env_with(s, |name| std::env::var(name).ok())
}

pub(crate) fn expand_env_with(s: &str, mut resolve: impl FnMut(&str) -> Option<String>) -> String {
    let mut clipboard = None;
    let mut resolve = |name: &str| {
        clipboard_variable::expand(name, &mut clipboard)
            .or_else(|| resolve(name))
    };
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) => {
                let name = &after[..end];
                let value = if let Some((variable, spec)) = name.split_once(":~") {
                    resolve_env_variable(variable, &mut resolve).and_then(|value| slice_env_value(&value, spec))
                } else {
                    resolve_env_variable(name, &mut resolve)
                };
                match value {
                    Some(v) => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &after[end + 1..];
            }
            None => {
                out.push_str(&rest[start..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

mod clipboard_variable;

fn resolve_env_variable(name: &str, resolve: &mut impl FnMut(&str) -> Option<String>) -> Option<String> {
    if let Some(date) = name.strip_prefix("$DATE").filter(|spec| spec.is_empty() || spec.starts_with([':', '+', '-'])) {
        date_variable::format(date, chrono::Local::now().naive_local())
    } else if let Some(folder) = name.strip_prefix('$').filter(|name| !name.is_empty()) {
        resolve(name).or_else(|| crate::win::places::folder_variable(folder))
    } else if !name.is_empty() {
        resolve(name)
    } else {
        None
    }
}

fn slice_env_value(value: &str, spec: &str) -> Option<String> {
    let (start, length) = spec.split_once(',').map_or((spec, None), |(start, length)| (start, Some(length)));
    let count = value.chars().count() as isize;
    let start = start.parse::<isize>().ok()?;
    let start = if start < 0 { count.saturating_add(start) } else { start }.clamp(0, count);
    let end = if let Some(length) = length {
        let length = length.parse::<isize>().ok()?;
        if length < 0 { count.saturating_add(length) } else { start.saturating_add(length) }
    } else { count }.clamp(start, count);
    Some(value.chars().skip(start as usize).take((end - start) as usize).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_variables_expand_substrings_without_splitting_unicode_and_resolve_known_folders() {
        let resolve = |name: &str| (name == "MC_TEST").then(|| "a한Ⅳ😀z".into());
        assert_eq!(expand_env_with("%MC_TEST:~1,3%/%MC_TEST:~-2%/%MC_TEST:~0,-2%", resolve), "한Ⅳ😀/😀z/a한Ⅳ");
        assert_eq!(expand_env_with("%MC_TEST:~9,2%/%MC_TEST:~x%/%UNKNOWN%", resolve), "/%MC_TEST:~x%/%UNKNOWN%");
        let downloads = crate::win::places::folder_path(&windows::Win32::UI::Shell::FOLDERID_Downloads).unwrap();
        assert_eq!(expand_env("%$Downloads%"), downloads.to_string_lossy());
        assert_eq!(expand_env("%${374DE290-123F-4565-9164-39C4925E467B}%"), downloads.to_string_lossy());
        assert_eq!(expand_env("%$PERSONAL%"), expand_env("%$Documents%"));
    }

    #[test]
    fn both_wsl_aliases_use_the_linux_location_as_the_distro_parent() {
        let local = Location::fs(r"C:\");
        let linux = Location::linux();
        for host in ["wsl.localhost", "WSL$"] {
            assert_eq!(local.network_target(&format!(r"\\{host}\")), Some(linux.clone()));
            let root = Location::fs(format!(r"\\{host}\Ubuntu-24.04\"));
            let home = Location::fs(format!(r"\\{host}\Ubuntu-24.04\home"));
            assert_eq!(home.parent(), Some((root.clone(), "home".into())));
            assert_eq!(root.parent(), Some((linux.clone(), "Ubuntu-24.04".into())));
        }
    }

    #[test]
    fn network_navigation_connects_computers_and_unc_share_roots() {
        let network = Location::Network(None);
        let computer = network.child_dir("Office");
        let share = computer.child_dir("Documents");
        assert_eq!(computer, Location::Network(Some("Office".into())));
        assert_eq!(computer.parent(), Some((network, "Office".into())));
        assert_eq!(share, Location::fs(r"\\Office\Documents\"));
        assert_eq!(share.parent(), Some((computer, "Documents".into())));
        assert_eq!(unc_parts(r"\\Office"), Some(("Office", "")));
        assert_eq!(unc_parts(r"\\Office\"), Some(("Office", "")));
    }

    #[test]
    fn wsl_directory_link_keeps_its_visible_ancestors_and_uses_its_target_for_io() {
        let root = Location::fs(r"\\wsl.localhost\Ubuntu\");
        let target = Path::new(r"\\wsl.localhost\Ubuntu\usr\bin");
        let mut bin = e("bin", true, 0);
        bin.wsl_link = Some(Arc::new(WslLink::Directory(target.to_path_buf())));

        let alias = root.entry_dir(&bin).unwrap();
        assert_eq!(alias.display(), r"\\wsl.localhost\Ubuntu\bin\");
        assert_eq!(alias.fs_path(), Some(target));
        assert_eq!(alias.parent(), Some((root.clone(), "bin".into())));
        assert_eq!(root.child_path(&bin), Some(PathBuf::from(r"\\wsl.localhost\Ubuntu\bin")));
        assert_eq!(alias.child_path(&e("tool", false, 1)), Some(target.join("tool")));

        let child = alias.entry_dir(&e("sub", true, 0)).unwrap();
        assert_eq!(child.display(), r"\\wsl.localhost\Ubuntu\bin\sub\");
        assert_eq!(child.fs_path(), Some(target.join("sub").as_path()));
        assert_eq!(child.parent(), Some((alias.clone(), "sub".into())));
        assert_eq!(child.fs_alias_at(Path::new(r"\\wsl.localhost\Ubuntu\bin")), Some(&alias));
    }

    fn e(name: &str, is_dir: bool, size: u64) -> FileEntry {
        FileEntry {
            name: name.into(),
            is_dir,
            is_parent: false,
            size,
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
    fn indexed_listing_sort_preserves_ties_and_permutations() {
        let mut rows: Vec<_> = (0..4096).map(|id| ((id * 7919) % 31, id)).collect();
        let mut expected = rows.clone();
        expected.sort_by_key(|row| row.0);
        let order = sorted_indices(&rows, |left, right| left.0.cmp(&right.0)).unwrap();
        apply_indices(&mut rows, order);
        assert_eq!(rows, expected);
    }

    #[test]
    fn reverse_index_order_matches_stable_sort_with_directories_and_duplicate_names() {
        let rows = [
            FileEntry::parent_entry(None, 0), e("alpha", true, 0), e("zeta", true, 0),
            e("x", false, 1), e("x", false, 1), e("x", false, 2), e("b", false, 1),
        ];
        for directories in [DirectorySort::Name, DirectorySort::Panel] {
            for column in [SortColumn::Size, SortColumn::Name, SortColumn::Ext] {
                let mut spec = SortOrder {
                    primary: SortSpec { column, reverse: false }, secondary: vec![], directories,
                };
                let original = spec.indices(&rows, None, None).unwrap();
                let previous = spec.primary;
                spec.primary.reverse = true;
                let expected = spec.indices(&rows, Some(original.clone()), None);
                assert_eq!(spec.indices(&rows, Some(original), Some(previous)), expected);
            }
        }
    }

    #[test]
    fn sorting_puts_parent_and_dirs_first() {
        let mut v = vec![
            e("b.txt", false, 5),
            e("Zeta", true, 0),
            FileEntry::parent_entry(None, 0),
            e("a.rs", false, 50),
            e("alpha", true, 0),
        ];
        sort_entries(&mut v, SortSpec::default());
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "alpha", "Zeta", "a.rs", "b.txt"]);

        sort_entries(&mut v, SortSpec { column: SortColumn::Size, reverse: false });
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "alpha", "Zeta", "a.rs", "b.txt"]);

        sort_entries(&mut v, SortSpec { column: SortColumn::Ext, reverse: true });
        let names: Vec<_> = v.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["..", "Zeta", "alpha", "b.txt", "a.rs"]);
    }

    #[test]
    fn locations_navigate_up() {
        let loc = Location::fs(r"d:\Work\MCommander");
        assert_eq!(loc.display(), r"d:\Work\MCommander\");
        let (up, name) = loc.parent().unwrap();
        assert_eq!(up.display(), r"d:\Work\");
        assert_eq!(name, "MCommander");
        let root = Location::fs("d:");
        assert_eq!(root.display(), r"d:\");
        assert!(root.parent().is_none());
        assert!(root.parent().is_none());
        assert_eq!(loc.drive_letter(), Some('D'));

        let arc = Location::Archive { archive: r"c:\x\a.zip".into(), inner: "sub/deep".into() };
        assert_eq!(arc.display(), r"c:\x\a.zip\sub\deep\");
        let (up, name) = arc.parent().unwrap();
        assert_eq!(name, "deep");
        let (up2, name2) = up.parent().unwrap();
        assert_eq!(name2, "sub");
        let (up3, name3) = up2.parent().unwrap();
        assert_eq!(name3, "a.zip");
        assert_eq!(up3, Location::fs(r"c:\x"));
    }

    #[test]
    fn windows_names_keep_exact_disk_and_unc_targets() {
        for (root, exact) in [(r"D:\files", r"\\?\D:\files"), (r"\\host\share\files", r"\\?\UNC\host\share\files")] {
            let folder = Location::fs(root);
            for name in ["nul", "PrN.md", "Lpt².txt", "папка ", "folder."] {
                let loc = folder.child_dir(name);
                assert_eq!(loc.fs_path().unwrap(), Path::new(exact).join(name));
                assert_eq!(loc.display(), format!("{root}\\{name}\\"));
                assert_eq!(loc.drive_letter(), folder.drive_letter());
                assert_eq!(loc.is_windows_network(), folder.is_windows_network());
                assert_eq!(loc.parent(), Some((folder.clone(), name.into())));
                assert_eq!(Location::fs(loc.display()), loc);
                assert_eq!(resolve_input_path(Path::new(root), name), loc.fs_path().unwrap());
            }
        }
    }

    #[test]
    fn input_paths_resolve_like_cd() {
        let base = Path::new(r"d:\Work\MCommander");
        assert_eq!(resolve_input_path(base, ".."), PathBuf::from(r"d:\Work"));
        assert_eq!(resolve_input_path(base, "\\"), PathBuf::from(r"d:\"));
        assert_eq!(resolve_input_path(base, "c:"), PathBuf::from(r"c:\"));
        assert_eq!(resolve_input_path(base, "src"), PathBuf::from(r"d:\Work\MCommander\src"));
        assert_eq!(resolve_input_path(base, r"\Windows"), PathBuf::from(r"d:\Windows"));
        assert_eq!(resolve_input_path(base, r"e:\x\..\y"), PathBuf::from(r"e:\y"));
    }

    #[test]
    fn pasted_paths() {
        assert_eq!(split_path_mask(r#"  "c:\Users\me\Downloads"  "#), (r"c:\Users\me\Downloads", None));
        assert_eq!(split_path_mask(r"c:\Users\me\Downloads\*.*"), (r"c:\Users\me\Downloads\", Some("*.*")));
        assert_eq!(split_path_mask(r#""d:\my src\*.rs""#), (r"d:\my src\", Some("*.rs")));
        assert_eq!(split_path_mask("?a.*"), ("", Some("?a.*")));
        assert_eq!(split_path_mask(r"..\*.txt;*.md | old*"), (r"..\", Some("*.txt;*.md | old*")));
        assert_eq!(split_path_mask(r"\\server\share\*.exe"), (r"\\server\share\", Some("*.exe")));
        assert_eq!(split_path_mask(r"\\?\D:\src\file.txt"), (r"\\?\D:\src\file.txt", None));
        assert_eq!(split_path_mask("sftp://me@nas/home/me/"), ("sftp://me@nas/home/me/", None));
        assert_eq!(split_path_mask("sftp://me@nas/home/me/*.rs"), ("sftp://me@nas/home/me/", Some("*.rs")));
        assert!(profile_path("~file.txt").is_none());
        assert!(profile_path(r".\~").is_none());
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        assert_eq!(profile_path(r"~\Документы").unwrap().unwrap(), home.join("Документы"));
        assert_eq!(profile_path("~/src/..").unwrap().unwrap(), home);

        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("a.zip");
        std::fs::write(&zip, b"PK").unwrap();
        std::fs::write(dir.path().join("plain.txt"), b"x").unwrap();
        assert_eq!(split_archive_path(&zip), Some((zip.clone(), String::new())));
        assert_eq!(split_archive_path(&zip.join("sub").join("deeper")), Some((zip.clone(), "sub/deeper".into())));
        assert_eq!(split_archive_path(&dir.path().join("plain.txt").join("x")), None);
        assert_eq!(split_archive_path(&dir.path().join("missing")), None);
    }

    #[test]
    fn env_expansion() {
        unsafe { std::env::set_var("MC_TEST_VAR", "hello") };
        assert_eq!(expand_env("%MC_TEST_VAR%\\x"), "hello\\x");
        assert_eq!(expand_env("100%"), "100%");
        assert_eq!(expand_env("%NOPE_NOT_SET%"), "%NOPE_NOT_SET%");
    }

    #[test]
    fn resolves_quoted_share_names_in_the_server_view_without_discovery() {
        let server = Location::Network(Some("aserver-store".into()));
        for (input, expected) in [
            (r#""Ящик Обмена""#, r"\\aserver-store\Ящик Обмена"),
            (r#""./Ящик Обмена/Входящие""#, r"\\aserver-store\Ящик Обмена\Входящие"),
            (r#""\\aserver-store\Ящик Обмена""#, r"\\aserver-store\Ящик Обмена"),
        ] {
            assert_eq!(server.network_target(input), Some(Location::fs(expected)), "{input}");
        }
        assert_eq!(server.network_target(".."), Some(Location::Network(None)));
        assert_eq!(server.network_target("."), Some(server.clone()));
        assert_eq!(server.network_target(r"C:\Users"), None);
        assert_eq!(Location::fs(r"C:\").network_target("Ящик Обмена"), None);
    }

    #[test]
    fn allocation_rounds_individual_files_for_each_volume() {
        let mut space = OccupiedSpace { source: Some(0), target: Some(0), ..Default::default() };
        for size in [0, 1, 1, 4096] {
            space.add_allocation(size, Some(4096), Some(1024));
        }
        assert_eq!(space.source, Some(12288));
        assert_eq!(space.target, Some(6144));
        space.add_allocation(1, None, Some(1024));
        assert_eq!(space.source, None);
        assert_eq!(space.target, Some(7168));
    }

    #[test]
    fn occupied_space_keeps_totals_when_a_nested_folder_denies_listing() {
        use std::{io::ErrorKind, process::Command, sync::atomic::AtomicBool};

        let root = tempfile::tempdir().unwrap();
        let blocked = root.path().join("blocked");
        let readable = root.path().join("readable");
        std::fs::create_dir(&blocked).unwrap();
        std::fs::create_dir(&readable).unwrap();
        std::fs::write(root.path().join("top.txt"), b"abc").unwrap();
        std::fs::write(readable.join("nested.txt"), b"12345").unwrap();
        std::fs::write(blocked.join("excluded.txt"), b"not counted").unwrap();
        let permissions = |op, entry| {
            let result = Command::new("icacls.exe").arg(&blocked).args([op, entry]).output().unwrap();
            assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        };
        // Deny only listing this test directory. Its metadata and siblings stay readable.
        permissions("/deny", "*S-1-1-0:(RD)");
        let listing = std::fs::read_dir(&blocked);
        let cancel = AtomicBool::new(false);
        let ignored = crate::ignore_list::IgnoreList::default();
        let result = occupied_space(&[root.path().to_owned()], Some(root.path()), &cancel, &ignored);
        let panel = directory_bytes(root.path(), &cancel, &ignored);
        let unavailable = directory_bytes(&blocked, &cancel, &ignored);
        permissions("/remove:d", "*S-1-1-0");

        assert_eq!(listing.unwrap_err().kind(), ErrorKind::PermissionDenied);
        assert_eq!(panel.unwrap(), DirectorySize::Partial(8));
        assert_eq!(unavailable.unwrap(), DirectorySize::Unavailable);
        assert_eq!(result.denied, 1);
        assert!(result.incomplete());
        assert_eq!((result.bytes, result.files, result.dirs), (8, 2, 3));
        let allocated = crate::win::cluster_size(root.path()).map(|unit| 2 * unit);
        assert_eq!((result.source, result.target), (allocated, allocated));
    }

    #[test]
    fn occupied_space_marks_missing_cancelled_and_linked_subtrees_incomplete() {
        use std::sync::atomic::AtomicBool;

        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("tree");
        let missing = root.path().join("missing");
        std::fs::create_dir(&data).unwrap();
        std::fs::write(data.join("entry.txt"), b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        let ignored = crate::ignore_list::IgnoreList::default();
        let result = occupied_space(&[data.clone(), missing], None, &cancel, &ignored);
        assert_eq!(result.errors, 1);
        assert_eq!((result.bytes, result.files), (3, 1));
        let cancelled = AtomicBool::new(true);
        assert!(occupied_space(std::slice::from_ref(&data), None, &cancelled, &ignored).cancelled);
        assert_eq!(directory_bytes(&data, &cancelled, &ignored).unwrap_err().kind(), std::io::ErrorKind::Interrupted);

        let loopback = data.join("cycle");
        let output = std::process::Command::new("cmd.exe").args(["/C", "mklink", "/J"])
            .arg(&loopback).arg(&data).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let result = occupied_space(std::slice::from_ref(&data), None, &cancel, &ignored);
        assert_eq!(result.links, 1);
        assert_eq!((result.bytes, result.files), (3, 1));
        assert_eq!(directory_bytes(&data, &cancel, &ignored).unwrap(), DirectorySize::Partial(3));
        let link = occupied_space(&[loopback], None, &cancel, &ignored);
        assert!(link.incomplete());
        assert_eq!((link.bytes, link.files), (0, 0));
    }

    #[test]
    #[ignore = "set MCOMMANDER_TEST_NTFS_MOUNT_FOLDER to a mounted Windows volume folder"]
    fn occupied_space_reports_a_real_volume_mount_as_incomplete() {
        use std::{os::windows::fs::MetadataExt, sync::atomic::AtomicBool};
        use windows::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;
        use windows::core::PCWSTR;

        let mount = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_MOUNT_FOLDER").unwrap());
        let mount: PathBuf = mount.components().collect();
        assert!(mount.is_absolute() && mount.parent().is_some());
        let wide = crate::win::wide_path(&mount.join(""));
        let mut guid = [0; 50];
        unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(wide.as_ptr()), &mut guid).unwrap() };
        assert_ne!(guid[0], 0);
        assert_ne!(mount.symlink_metadata().unwrap().file_attributes() & ATTR_REPARSE, 0);
        let result = occupied_space(&[mount], None, &AtomicBool::new(false), &Default::default());
        assert!(result.incomplete());
        assert_eq!((result.bytes, result.files), (0, 0));
    }

    #[test]
    #[ignore = "set MCOMMANDER_TEST_NTFS_MOUNT_FOLDER and MCOMMANDER_TEST_NTFS_MOUNT_FILE"]
    fn occupied_space_uses_cluster_size_inside_a_real_volume_mount() {
        use std::{os::windows::fs::MetadataExt, sync::atomic::AtomicBool};
        use windows::Win32::Storage::FileSystem::{GetDiskFreeSpaceW, GetVolumeNameForVolumeMountPointW};
        use windows::core::PCWSTR;

        let mount = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_MOUNT_FOLDER").unwrap());
        let mount: PathBuf = mount.components().collect();
        let relative = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_NTFS_MOUNT_FILE").unwrap());
        assert!(relative.components().all(|part| matches!(part, std::path::Component::Normal(_))));
        let file = mount.join(relative);
        let metadata = file.symlink_metadata().unwrap();
        assert!(metadata.is_file() && metadata.file_attributes() & ATTR_REPARSE == 0);
        assert_ne!(metadata.len(), 0);
        let wide = crate::win::wide_path(&mount.join(""));
        let (mut sectors, mut bytes) = (0, 0);
        let mut guid = [0; 50];
        unsafe {
            GetVolumeNameForVolumeMountPointW(PCWSTR(wide.as_ptr()), &mut guid).unwrap();
            GetDiskFreeSpaceW(PCWSTR(guid.as_ptr()), Some(&mut sectors), Some(&mut bytes), None, None).unwrap();
        }
        let unit = u64::from(sectors) * u64::from(bytes);
        let result = occupied_space(&[file], Some(&mount), &AtomicBool::new(false), &Default::default());
        assert!(!result.incomplete());
        assert_eq!((result.bytes, result.files, result.dirs), (metadata.len(), 1, 0));
        let rounded = Some(metadata.len().div_ceil(unit) * unit);
        assert_eq!((result.source, result.target), (rounded, rounded));
    }

    #[test]
    #[ignore = "set MCOMMANDER_TEST_SMB_FILE to a regular nonempty file on an SMB share"]
    fn occupied_space_on_a_real_smb_share() {
        use std::{os::windows::fs::MetadataExt, path::{Component, Prefix}, sync::atomic::AtomicBool};
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceW;
        use windows::core::PCWSTR;

        let file = PathBuf::from(std::env::var_os("MCOMMANDER_TEST_SMB_FILE").unwrap());
        let Some(Component::Prefix(prefix)) = file.components().next() else { panic!("Expected an SMB UNC path") };
        assert!(matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..)));
        let root = Path::new(prefix.as_os_str()).join("\\");
        let metadata = file.symlink_metadata().unwrap();
        assert!(metadata.is_file() && metadata.file_attributes() & ATTR_REPARSE == 0);
        assert_ne!(metadata.len(), 0);
        let wide = crate::win::wide_path(&root);
        let (mut sectors, mut bytes) = (0, 0);
        unsafe {
            GetDiskFreeSpaceW(PCWSTR(wide.as_ptr()), Some(&mut sectors), Some(&mut bytes), None, None).unwrap();
        }
        let unit = u64::from(sectors) * u64::from(bytes);
        let result = occupied_space(&[file], Some(&root), &AtomicBool::new(false), &Default::default());
        assert!(!result.incomplete());
        assert_eq!((result.bytes, result.files), (metadata.len(), 1));
        let rounded = Some(metadata.len().div_ceil(unit) * unit);
        assert_eq!((result.source, result.target), (rounded, rounded));
    }

    #[test]
    fn lists_real_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let list = list_fs(dir.path(), ListOptions::default()).unwrap();
        assert!(list[0].is_parent);
        let file = list.iter().find(|e| e.name == "a.txt").unwrap();
        assert_eq!(file.size, 5);
        assert!(list.iter().any(|e| e.name == "sub" && e.is_dir));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(dir_size(dir.path(), &cancel, &Default::default()), (5, 1, 1));
    }

    #[test]
    fn recursive_counts_skip_ignored_files_and_subtrees() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("folder");
        std::fs::create_dir_all(dir.join("cache")).unwrap();
        std::fs::write(dir.join("cache/retained.log"), b"cache").unwrap();
        std::fs::write(dir.join("hidden.bak"), b"backup").unwrap();
        std::fs::write(dir.join("visible.txt"), b"abc").unwrap();
        let ignored = crate::ignore_list::IgnoreList::parse("*.bak\ncache\\");
        let cancel = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(directory_bytes(&dir, &cancel, &ignored).unwrap(), DirectorySize::Complete(3));
        assert_eq!(dir_size(&dir, &cancel, &ignored), (3, 1, 0));
        let totals = occupied_space(&[dir], Some(root.path()), &cancel, &ignored);
        assert_eq!((totals.bytes, totals.files, totals.dirs), (3, 1, 1));
        assert!(!totals.incomplete());
    }
}
