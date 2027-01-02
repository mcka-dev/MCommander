//! Win32 integration: drives, shell execution, recycle bin, file clipboard,
//! shell icons, property sheets and a keyboard hook on the main window.

pub mod admin_listing;
pub(crate) mod drop_target;
pub(crate) mod file_dialog;
pub mod file_operation;
pub(crate) mod ntfs_security;
pub(crate) mod ntfs_editor;
pub(crate) mod shares;
pub mod instance;
pub(crate) mod lister_menu;
mod menu_site;
pub(crate) mod archive_drag;
pub mod places;
pub mod wsl;
pub(crate) mod volume;

use std::ffi::{OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND, LPARAM, LRESULT, MAX_PATH, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits, GetObjectW,
    HGDIOBJ, RDW_INTERNALPAINT, RDW_UPDATENOW, RedrawWindow, ReleaseDC, ValidateRect,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetShortPathNameW, GetVolumeInformationW,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GHND, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::SystemServices::{APPCOMMAND_BROWSER_BACKWARD, APPCOMMAND_BROWSER_FORWARD};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetKeyState, VK_ADD, VK_APPS, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_DELETE, VK_DIVIDE, VK_F10, VK_MENU, VK_MULTIPLY, VK_SHIFT, VK_SUBTRACT,
};
use windows::Win32::UI::Shell::{
    DROPFILES, DefSubclassProc, DragQueryFileW, HDROP, IContextMenu, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHDefExtractIconW, SHELLEXECUTEINFOW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_SMALLICON, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW, SHGFI_FLAGS, SHOP_FILEPATH, SHObjectProperties, SetWindowSubclass, ShellExecuteExW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, FAPPCOMMAND_MASK, GetIconInfo, HICON, HMENU, HTCAPTION, ICONINFO, SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_TOPALIGN, TRACK_POPUP_MENU_FLAGS,
    DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE, DBT_DEVNODES_CHANGED, DBT_DEVTYP_VOLUME, DEV_BROADCAST_HDR, DEV_BROADCAST_VOLUME,
    WM_APPCOMMAND, WM_CHAR, WM_DEVICECHANGE, WM_DRAWITEM, WM_INITMENUPOPUP, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MEASUREITEM, WM_MENUCHAR, WM_NCLBUTTONDOWN, WM_RBUTTONDOWN, WM_SYSCHAR, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_XBUTTONDOWN,
    SIZE_RESTORED, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_PAINT, WM_SIZE,
};
use windows::core::PCWSTR;

pub(crate) struct HttpHandle(pub(crate) *mut c_void);

impl HttpHandle {
    pub(crate) fn new(raw: *mut c_void) -> std::io::Result<Self> {
        if raw.is_null() {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        let _ = unsafe { windows::Win32::Networking::WinHttp::WinHttpCloseHandle(self.0) };
    }
}

const WINDOWS_EPOCH_OFFSET: std::time::Duration = std::time::Duration::from_secs(11_644_473_600);

fn time_from_ticks(ticks: u64) -> Option<std::time::SystemTime> {
    (std::time::UNIX_EPOCH - WINDOWS_EPOCH_OFFSET)
        .checked_add(std::time::Duration::new(ticks / 10_000_000, (ticks % 10_000_000) as u32 * 100))
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn wide_path(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn pcwstr(v: &[u16]) -> PCWSTR {
    PCWSTR(v.as_ptr())
}

// ---------------------------------------------------------------------------
// Drives

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Cdrom,
    Ram,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveInfo {
    pub letter: char,
    pub kind: DriveKind,
}

pub fn drives() -> Vec<DriveInfo> {
    drive_snapshot().unwrap_or_default()
}

pub(crate) fn drive_snapshot() -> Option<Vec<DriveInfo>> {
    let mask = unsafe { GetLogicalDrives() };
    if mask == 0 { return None; }
    Some((0..26)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let letter = (b'A' + i as u8) as char;
            let root = wide(&format!("{letter}:\\"));
            let kind = match unsafe { GetDriveTypeW(pcwstr(&root)) } {
                2 => DriveKind::Removable,
                3 => DriveKind::Fixed,
                4 => DriveKind::Network,
                5 => DriveKind::Cdrom,
                6 => DriveKind::Ram,
                _ => DriveKind::Unknown,
            };
            DriveInfo { letter, kind }
        })
        .collect())
}

/// Windows compatibility junctions deny enumeration at the old name.
pub(crate) fn compatibility_junction_target(path: &Path) -> Option<PathBuf> {
    use crate::format::{ATTR_DIRECTORY, ATTR_HIDDEN, ATTR_REPARSE, ATTR_SYSTEM};
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};

    fn on_fixed_drive(path: &Path) -> bool {
        let Some(Component::Prefix(prefix)) = path.components().next() else { return false };
        let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else { return false };
        let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
        path.is_absolute() && unsafe { GetDriveTypeW(pcwstr(&root)) } == DRIVE_FIXED
    }

    const ATTRS: u32 = ATTR_DIRECTORY | ATTR_HIDDEN | ATTR_REPARSE | ATTR_SYSTEM;
    if !on_fixed_drive(path) || path.symlink_metadata().ok()?.file_attributes() & ATTRS != ATTRS {
        return None;
    }
    let target = path.read_link().ok()?;
    on_fixed_drive(&target).then(|| crate::vfs::normalize_dir(&target))
}

/// Returns the UNC path of an existing Windows drive mapping.
pub fn mapped_drive_path(letter: char) -> Option<String> {
    use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows::Win32::NetworkManagement::WNet::WNetGetConnectionW;
    use windows::core::PWSTR;

    let local = wide(&format!("{letter}:"));
    let mut buffer = vec![0u16; 260];
    let mut len = buffer.len() as u32;
    let mut status = unsafe { WNetGetConnectionW(pcwstr(&local), Some(PWSTR(buffer.as_mut_ptr())), &mut len) };
    if status == ERROR_MORE_DATA {
        buffer.resize(len as usize, 0);
        status = unsafe { WNetGetConnectionW(pcwstr(&local), Some(PWSTR(buffer.as_mut_ptr())), &mut len) };
    }
    (status == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&buffer[..buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len())]))
}

/// Lists network folders exposed by Windows Shell. Call on a listing thread.
pub fn shell_network_folders(host: Option<&str>) -> Result<Vec<(String, Option<places::ShellId>)>, String> {
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
    use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_HIDDEN};
    use windows::Win32::UI::Shell::{
        BHID_EnumItems, FOLDERID_NetworkFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT, SHCreateItemFromParsingName,
        SHGetKnownFolderItem, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
    };

    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(|e| e.message())?;
        let result = (|| -> windows::core::Result<_> {
            let folder: IShellItem = match host {
                Some(host) => SHCreateItemFromParsingName(pcwstr(&wide(&format!(r"\\{host}"))), None)?,
                None => SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DEFAULT, None)?,
            };
            let children: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            let mut paths = Vec::new();
            loop {
                let mut next = [None];
                children.Next(&mut next, None)?;
                let [Some(item)] = next else { break };
                if item.GetAttributes(SFGAO_FOLDER | SFGAO_HIDDEN).ok() != Some(SFGAO_FOLDER) {
                    continue;
                }
                if let Ok(name) = item.GetDisplayName(SIGDN_FILESYSPATH).or_else(|_| item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)) {
                    let path = name.to_string();
                    CoTaskMemFree(Some(name.0.cast()));
                    if let Ok(path) = path {
                        paths.push((path, places::ShellId::from_item(&item).ok()));
                    }
                }
            }
            Ok(paths)
        })();
        CoUninitialize();
        result.map_err(|e| e.message())
    }
}

pub(crate) fn network_drive_dialog(hwnd: Option<HWND>, disconnect: bool) -> std::io::Result<bool> {
    use windows::Win32::NetworkManagement::WNet::{
        RESOURCETYPE_DISK, WNetConnectionDialog, WNetDisconnectDialog,
    };
    let owner = hwnd.ok_or_else(|| std::io::Error::other("The main window is unavailable."))?;
    let status = unsafe {
        if disconnect {
            WNetDisconnectDialog(Some(owner), RESOURCETYPE_DISK.0)
        } else {
            WNetConnectionDialog(owner, RESOURCETYPE_DISK.0)
        }
    };
    network_dialog_result(status.0)
}

fn network_dialog_result(status: u32) -> std::io::Result<bool> {
    match status {
        0 => Ok(true),
        u32::MAX => Ok(false),
        code => Err(std::io::Error::from_raw_os_error(code as i32)),
    }
}

#[test]
fn network_drive_dialog_distinguishes_success_cancel_and_provider_failure() {
    assert!(network_dialog_result(0).unwrap());
    assert!(!network_dialog_result(u32::MAX).unwrap());
    assert_eq!(network_dialog_result(5).unwrap_err().raw_os_error(), Some(5));
    assert!(network_drive_dialog(None, false).is_err());
    assert!(network_drive_dialog(None, true).is_err());
}

/// Volume label; may block on slow or disconnected drives, so call it off the UI thread.
pub fn volume_label(root: &Path) -> Option<String> {
    let w = wide_path(root);
    let mut buf = [0u16; 261];
    unsafe { GetVolumeInformationW(pcwstr(&w), Some(&mut buf), None, None, None, None) }.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Allocation unit of the volume containing a directory (including mount points).
pub fn cluster_size(dir: &Path) -> Option<u64> {
    use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceW;
    let root = volume_root(dir)?;
    let (mut sectors, mut bytes) = (0, 0);
    unsafe {
        GetDiskFreeSpaceW(pcwstr(&root), Some(&mut sectors), Some(&mut bytes), None, None).ok()?;
    }
    let size = u64::from(sectors) * u64::from(bytes);
    (size != 0).then_some(size)
}

fn volume_root(dir: &Path) -> Option<Vec<u16>> {
    use std::path::{Component, Prefix};
    use windows::Win32::Storage::FileSystem::GetVolumePathNameW;

    if let Some(root) = unc_share_root(dir) {
        return Some(wide_path(&root));
    }
    let path = wide_path(dir);
    let mut root = vec![0u16; path.len().max(261) + 1];
    if unsafe { GetVolumePathNameW(pcwstr(&path), &mut root) }.is_ok() {
        return Some(root);
    }
    let Component::Prefix(prefix) = dir.components().next()? else { return None };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)) {
        return None;
    }
    let root = wide_path(&Path::new(prefix.as_os_str()).join("\\"));
    (unsafe { GetDriveTypeW(pcwstr(&root)) } == DRIVE_REMOTE).then_some(root)
}

fn unc_share_root(path: &Path) -> Option<PathBuf> {
    use std::path::{Component, Prefix};
    let Component::Prefix(prefix) = path.components().next()? else { return None };
    match prefix.kind() {
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share)
            if !server.is_empty() && !share.is_empty() =>
        {
            Some(Path::new(prefix.as_os_str()).join("\\"))
        }
        _ => None,
    }
}

#[test]
fn allocation_queries_use_the_unc_share_root_with_a_trailing_separator() {
    for (path, root) in [
        (r"\\server\share\folder\child", r"\\server\share\"),
        (r"\\?\UNC\server\share\folder", r"\\?\UNC\server\share\"),
    ] {
        assert_eq!(unc_share_root(Path::new(path)).unwrap().as_os_str(), root);
    }
    for path in [r"\\server", r"C:\folder", r"folder\child"] {
        assert_eq!(unc_share_root(Path::new(path)), None);
    }
}

/// (free bytes available to the caller, total bytes).
pub fn disk_space(path: &Path) -> Option<(u64, u64)> {
    disk_space_wide(&wide_path(path))
}

fn disk_space_wide(path: &[u16]) -> Option<(u64, u64)> {
    let (mut free, mut total) = (0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(pcwstr(path), Some(&mut free), Some(&mut total), None) }.ok()?;
    Some((free, total))
}

pub struct VolumeSpace {
    pub root: PathBuf,
    pub free: u64,
    pub total: u64,
}

pub fn volume_space(dir: &Path) -> Option<VolumeSpace> {
    use std::os::windows::ffi::OsStringExt;

    let root = volume_root(dir)?;
    let (free, total) = disk_space_wide(&root).or_else(|| disk_space(dir))?;
    let end = root.iter().position(|&ch| ch == 0)?;
    let root = PathBuf::from(std::ffi::OsString::from_wide(&root[..end]));
    Some(VolumeSpace { root, free, total })
}

// ---------------------------------------------------------------------------
// Shell

pub fn shell_open(target: &Path, dir: Option<&Path>) -> Result<(), String> {
    shell_execute("open", &target.to_string_lossy(), "", dir)
}

pub(crate) fn file_version(path: &Path) -> Option<(u32, u32)> {
    use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW};
    use windows::core::w;

    if !path.extension().is_some_and(|ext| ["exe", "dll", "ocx", "sys", "wcx", "wfx", "wlx", "wdx", "wcx64", "wfx64", "wlx64", "wdx64"]
        .iter().any(|e| ext.eq_ignore_ascii_case(e)))
    {
        return None;
    }
    let path = wide_path(path);
    let length = unsafe { GetFileVersionInfoSizeW(pcwstr(&path), None) };
    if length == 0 { return None; }
    let mut buffer = vec![0u8; length as usize];
    unsafe { GetFileVersionInfoW(pcwstr(&path), None, length, buffer.as_mut_ptr().cast()) }.ok()?;
    let mut fixed = std::ptr::null_mut();
    let mut size = 0;
    if !unsafe { VerQueryValueW(buffer.as_ptr().cast(), w!("\\"), &mut fixed, &mut size) }.as_bool()
        || fixed.is_null() || size as usize != std::mem::size_of::<VS_FIXEDFILEINFO>()
    {
        return None;
    }
    let info = unsafe { fixed.cast::<VS_FIXEDFILEINFO>().read_unaligned() };
    (info.dwSignature == 0xFEEF04BD).then_some((info.dwFileVersionMS, info.dwFileVersionLS))
}

pub(crate) fn create_shortcut(target: &Path, shortcut: &Path) -> std::io::Result<()> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::Interface;

    let parent = shortcut.parent().unwrap_or(Path::new("."));
    let stage = tempfile::Builder::new().prefix("mc-shortcut-").tempdir_in(parent)?;
    let file = stage.path().join("shortcut.lnk");
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(std::io::Error::other)?;
    let result = (|| unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(pcwstr(&wide_path(target)))?;
        let persist: IPersistFile = link.cast()?;
        persist.Save(pcwstr(&wide_path(&file)), true)
    })();
    unsafe { CoUninitialize() };
    result.map_err(std::io::Error::other)?;
    crate::safe_output::move_new(&file, shortcut)
}

pub(crate) fn shortcut_path(shortcut: &Path) -> std::io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, STGM_READ};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink, SLGP_RAWPATH};
    use windows::core::Interface;

    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok() }.map_err(std::io::Error::other)?;
    let result: windows::core::Result<PathBuf> = (|| unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        let persist: IPersistFile = link.cast()?;
        persist.Load(pcwstr(&wide_path(shortcut)), STGM_READ)?;
        let mut path = vec![0u16; 32768];
        link.GetPath(&mut path, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        let length = path.iter().position(|&char| char == 0).unwrap_or(path.len());
        Ok(PathBuf::from(std::ffi::OsString::from_wide(&path[..length])))
    })();
    unsafe { CoUninitialize() };
    result.map_err(std::io::Error::other)
}

// Only explicit preview verbs are eligible. Never fall through to "open" on executable files.
fn preview_verb(path: &Path, mut registered: impl FnMut(&str, &str) -> bool) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    if ext.is_empty() || ext.contains([':', '/', '\\']) { return None; }
    let extension = format!(".{ext}");
    ["QuickView", "Preview"].into_iter().find(|verb| registered(&extension, verb))
}

pub(crate) fn default_application(extension: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_FRIENDLYAPPNAME};
    let extension = wide(extension);
    let mut length = 0;
    unsafe {
        AssocQueryStringW(ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_FRIENDLYAPPNAME, pcwstr(&extension), PCWSTR::null(), None, &mut length).ok().ok()?;
        if length == 0 || length > 32768 { return None; }
        let mut output = vec![0; length as usize];
        AssocQueryStringW(ASSOCF_INIT_IGNOREUNKNOWN, ASSOCSTR_FRIENDLYAPPNAME, pcwstr(&extension), PCWSTR::null(),
            Some(windows::core::PWSTR(output.as_mut_ptr())), &mut length).ok().ok()?;
        Some(String::from_utf16_lossy(output.split(|&c| c == 0).next()?))
    }
}

pub(crate) fn try_preview(path: &Path) -> bool {
    use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_NONE, ASSOCSTR_COMMAND};
    let verb = preview_verb(path, |ext, verb| {
        let mut length = 0;
        unsafe {
            AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_COMMAND, pcwstr(&wide(ext)), pcwstr(&wide(verb)), None, &mut length).is_ok()
                && length > 1
        }
    });
    verb.is_some_and(|verb| shell_execute(verb, &path.to_string_lossy(), "", path.parent()).is_ok())
}

#[test]
fn preview_requires_an_explicit_shell_handler() {
    let path = Path::new("Два слова.txt");
    assert_eq!(preview_verb(path, |ext, verb| ext == ".txt" && verb == "Preview"), Some("Preview"));
    assert_eq!(preview_verb(path, |_, _| true), Some("QuickView"));
    assert_eq!(preview_verb(path, |_, verb| verb == "open"), None);
    assert!(!try_preview(Path::new("missing.mc-unknown-77461")));
}

#[test]
#[ignore = "registers a temporary per-user Shell preview association and launches a local fixture"]
fn registered_shell_preview_runs_the_handler_with_the_unicode_path() {
    check_registered_verb("Preview", |path| assert!(try_preview(path)));
}

#[test]
#[ignore = "registers a temporary print verb that copies only a local test fixture"]
fn p3_live_registered_print_handler_receives_the_unicode_path() {
    check_registered_verb("print", |path| crate::printing::print_file(path).unwrap());
}

#[cfg(test)]
fn check_registered_verb(verb: &str, invoke: impl FnOnce(&Path)) {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteTreeW, RegSetKeyValueW};
    let temp = tempfile::tempdir().unwrap();
    let suffix: String = temp.path().file_name().unwrap().to_string_lossy().chars().filter(char::is_ascii_alphanumeric).collect();
    let identifier = format!("mcpreview{suffix}");
    let extension = format!(".{identifier}");
    let association = format!("Software\\Classes\\{extension}");
    let class = format!("Software\\Classes\\{identifier}");
    struct Cleanup(Vec<String>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for key in &self.0 {
                unsafe { let _ = RegDeleteTreeW(HKEY_CURRENT_USER, pcwstr(&wide(key))); }
            }
        }
    }
    let _cleanup = Cleanup(vec![association.clone(), class.clone()]);
    let configure = |key: &str, value: &str| {
        let data = wide(value);
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, pcwstr(&wide(key)), PCWSTR::null(), REG_SZ.0,
                Some(data.as_ptr().cast()), (data.len() * 2) as u32).ok().unwrap();
        }
    };
    let source = temp.path().join(format!("проба с пробелами{extension}"));
    let marker = temp.path().join("handler-copy.txt");
    std::fs::write(&source, b"preview test data").unwrap();
    configure(&association, &identifier);
    let command = format!(r#"cmd.exe /d /c copy /b "%1" "{}""#, marker.display());
    configure(&format!("{class}\\shell\\{verb}\\command"), &command);
    invoke(&source);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        if std::fs::read(&marker).is_ok_and(|bytes| bytes == b"preview test data") { break; }
        assert!(std::time::Instant::now() < deadline, "The {verb} handler did not copy the fixture.");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub fn shell_execute(verb: &str, file: &str, params: &str, dir: Option<&Path>) -> Result<(), String> {
    let verb_w = wide(verb);
    let file_w = wide(file);
    let params_w = wide(params);
    let dir_w = dir.map(wide_path);
    let res = unsafe {
        ShellExecuteW(
            None,
            pcwstr(&verb_w),
            pcwstr(&file_w),
            if params.is_empty() { PCWSTR::null() } else { pcwstr(&params_w) },
            dir_w.as_ref().map(|d| pcwstr(d)).unwrap_or(PCWSTR::null()),
            SW_SHOWNORMAL,
        )
    };
    let code = res.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(match code {
            2 => "File not found".into(),
            3 => "Path not found".into(),
            5 => "Access denied".into(),
            31 => "No application is associated with this file type".into(),
            c => format!("ShellExecute failed (code {c})"),
        })
    }
}

pub fn show_properties(hwnd: Option<HWND>, path: &Path) {
    let w = wide_path(path);
    unsafe {
        let _ = SHObjectProperties(hwnd, SHOP_FILEPATH, pcwstr(&w), PCWSTR::null());
    }
}

pub(crate) fn show_property_page(hwnd: Option<HWND>, path: &Path, page: &str) -> bool {
    let path = wide_path(path);
    let page = wide(page);
    unsafe { SHObjectProperties(hwnd, SHOP_FILEPATH, pcwstr(&path), pcwstr(&page)).as_bool() }
}

pub fn shield_icon() -> Option<IconImage> {
    use windows::Win32::UI::Shell::{SHGetStockIconInfo, SHSTOCKICONINFO, SHGSI_ICON, SHGSI_SMALLICON, SIID_SHIELD};
    let mut info = SHSTOCKICONINFO { cbSize: size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
    unsafe {
        SHGetStockIconInfo(SIID_SHIELD, SHGSI_ICON | SHGSI_SMALLICON, &mut info).ok()?;
        let image = icon_to_rgba(info.hIcon);
        let _ = DestroyIcon(info.hIcon);
        image
    }
}

/// Explorer-style type name ("Text Document") for a file name.
pub fn type_name(name: &str, is_dir: bool) -> String {
    let w = wide(name);
    let mut info = SHFILEINFOW::default();
    let attrs = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    unsafe {
        SHGetFileInfoW(
            pcwstr(&w),
            attrs,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
    }
    let len = info.szTypeName.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&info.szTypeName[..len])
}

// ---------------------------------------------------------------------------
// Icons

pub struct IconImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Shell icon for a path. With `generic`, the file is not touched and only
/// its name and attributes determine the icon.
pub fn shell_icon(path: &Path, is_dir: bool, generic: bool, large: bool) -> Option<IconImage> {
    let w = wide_path(path);
    let mut flags = SHGFI_ICON | if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
    if generic {
        flags |= SHGFI_USEFILEATTRIBUTES;
    }
    let attrs: FILE_FLAGS_AND_ATTRIBUTES = if is_dir { FILE_ATTRIBUTE_DIRECTORY } else { FILE_ATTRIBUTE_NORMAL };
    unsafe { icon_from_shell_info(pcwstr(&w), attrs, flags) }
}

/// The caller supplies a valid wide path or absolute PIDL as selected by `flags`.
unsafe fn icon_from_shell_info(item: PCWSTR, attrs: FILE_FLAGS_AND_ATTRIBUTES, flags: SHGFI_FLAGS) -> Option<IconImage> {
    let mut info = SHFILEINFOW::default();
    let ok = unsafe {
        SHGetFileInfoW(item, attrs, Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, flags)
    };
    if ok == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let img = icon_to_rgba(info.hIcon);
    unsafe {
        let _ = DestroyIcon(info.hIcon);
    }
    img
}

/// An icon resource of an exe, dll or ico file at about `size` pixels;
/// `index` as in ExtractIcon (negative numbers are resource ids). Other
/// files get their large shell icon.
pub fn extract_icon(path: &str, index: i32, size: u32) -> Option<IconImage> {
    let w = wide(path);
    let mut icon = HICON::default();
    let hr = unsafe { SHDefExtractIconW(pcwstr(&w), index, 0, Some(&mut icon), None, size) };
    if hr == windows::Win32::Foundation::S_OK && !icon.is_invalid() {
        let img = icon_to_rgba(icon);
        unsafe {
            let _ = DestroyIcon(icon);
        }
        return img;
    }
    let path = Path::new(path);
    shell_icon(path, path.is_dir(), false, true)
}

/// Number of icons in an exe, dll or ico file.
pub fn icon_count(path: &str) -> u32 {
    let w = wide(path);
    unsafe { windows::Win32::UI::Shell::ExtractIconExW(pcwstr(&w), -1, None, None, 0) }
}

/// Starts a program or opens a document through the shell (`verb` "open"
/// or "runas" for administrator rights). `show` is a SW_ value. Returns the
/// process handle when there is one; pass it to [`delete_when_done`].
pub fn shell_execute_ex(hwnd: Option<HWND>, verb: &str, file: &str, params: &str, dir: Option<&Path>, show: i32) -> Result<Option<isize>, String> {
    try_shell_execute_ex(hwnd, verb, file, params, dir, show).map_err(|e| e.message())
}

fn try_shell_execute_ex(hwnd: Option<HWND>, verb: &str, file: &str, params: &str, dir: Option<&Path>, show: i32) -> windows::core::Result<Option<isize>> {
    let (verb_w, file_w, params_w) = (wide(verb), wide(file), wide(params));
    let dir_w = dir.map(wide_path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // NOASYNC: otherwise the shell may finish the start asynchronously
        // through this thread's message loop, which froze the window when a
        // program was started right after a dialog closed.
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOASYNC,
        hwnd: hwnd.unwrap_or_default(),
        lpVerb: pcwstr(&verb_w),
        lpFile: pcwstr(&file_w),
        lpParameters: if params.is_empty() { PCWSTR::null() } else { pcwstr(&params_w) },
        lpDirectory: dir_w.as_ref().map(|d| pcwstr(d)).unwrap_or(PCWSTR::null()),
        nShow: show,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }?;
    Ok((!info.hProcess.is_invalid()).then_some(info.hProcess.0 as isize))
}

/// Deletes a temporary file once the process ends (or after a minute when
/// there is no process to wait for), and closes the process handle.
pub fn delete_when_done(process: Option<isize>, file: PathBuf) {
    std::thread::spawn(move || {
        use windows::Win32::System::Threading::{INFINITE, WaitForSingleObject};
        match process {
            Some(h) => unsafe {
                let handle = HANDLE(h as *mut c_void);
                WaitForSingleObject(handle, INFINITE);
                let _ = windows::Win32::Foundation::CloseHandle(handle);
            },
            None => std::thread::sleep(std::time::Duration::from_secs(60)),
        }
        let _ = std::fs::remove_file(file);
    });
}

/// Closes a process handle from [`shell_execute_ex`] that isn't needed.
pub fn close_process(process: Option<isize>) {
    if let Some(h) = process {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(HANDLE(h as *mut c_void));
        }
    }
}

/// Pixels of a GDI bitmap as top-down BGRA.
fn bitmap_bgra(hbm: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<(usize, usize, Vec<u8>)> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(HGDIOBJ(hbm.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth as usize, bm.bmHeight.unsigned_abs() as usize);
        if w == 0 || h == 0 || w.checked_mul(h)? > 64 * 1024 * 1024 { return None; }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let dc = GetDC(None);
        let mut bgra = vec![0u8; w * h * 4];
        let lines = GetDIBits(dc, hbm, 0, h as u32, Some(bgra.as_mut_ptr() as *mut c_void), &mut bmi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        (lines > 0).then_some((w, h, bgra))
    }
}

/// Explorer's thumbnail for a file or folder (pictures, videos, documents),
/// falling back to its large icon, scaled to fit `size` pixels.
pub fn shell_thumbnail(path: &Path, size: i32) -> Option<IconImage> {
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::System::Com::IBindCtx;
    use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT};
    let w = wide_path(path);
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(pcwstr(&w), None::<&IBindCtx>).ok()?;
        let hbm = factory.GetImage(SIZE { cx: size, cy: size }, SIIGBF_RESIZETOFIT).ok()?;
        take_thumbnail(hbm)
    }
}

pub(crate) fn take_thumbnail(hbm: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<IconImage> {
    if hbm.is_invalid() { return None; }
    unsafe {
        let pixels = bitmap_bgra(hbm);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        let (w, h, mut rgba) = pixels?;
        // 32-bit shell bitmaps are premultiplied; all-zero alpha means opaque.
        let has_alpha = rgba.chunks_exact(4).any(|p| p[3] != 0);
        for p in rgba.chunks_exact_mut(4) {
            let a = if has_alpha { p[3] } else { 255 };
            let un = |c: u8| if a == 0 || a == 255 { c } else { ((c as u32 * 255) / a as u32).min(255) as u8 };
            let pixel = [un(p[2]), un(p[1]), un(p[0]), a];
            p.copy_from_slice(&pixel);
        }
        Some(IconImage { width: w, height: h, rgba })
    }
}

pub(crate) fn icon_to_rgba(icon: HICON) -> Option<IconImage> {
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii).ok()?;
        let color = (!ii.hbmColor.is_invalid()).then(|| bitmap_bgra(ii.hbmColor)).flatten();
        let mask = (!ii.hbmMask.is_invalid()).then(|| bitmap_bgra(ii.hbmMask)).flatten();
        for hbm in [ii.hbmColor, ii.hbmMask] {
            if !hbm.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(hbm.0));
            }
        }
        let (w, h, mut rgba) = color?;
        // Monochrome masks of colour icons have the colour bitmap's size.
        let mask = mask.filter(|(mw, mh, _)| *mw == w && *mh >= h).map(|(_, _, m)| m);
        let has_mask = mask.is_some();
        let mask = mask.unwrap_or_default();
        let has_alpha = rgba.chunks_exact(4).any(|p| p[3] != 0);
        for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
            let a = if has_alpha {
                p[3]
            } else if has_mask && mask[i * 4] != 0 {
                0
            } else {
                255
            };
            p.swap(0, 2);
            p[3] = a;
        }
        Some(IconImage { width: w, height: h, rgba })
    }
}

// ---------------------------------------------------------------------------
// Text and file clipboard (CF_HDROP + "Preferred DropEffect", compatible with Explorer)

const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;
const DROPEFFECT_LINK: u32 = 4;

fn drop_effect_format() -> u32 {
    let name = wide("Preferred DropEffect");
    unsafe { RegisterClipboardFormatW(pcwstr(&name)) }
}

pub fn clipboard_has_text() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() }
}

pub fn clipboard_text() -> Option<String> {
    clipboard_text_up_to(usize::MAX)
}

pub(crate) fn play_operation_sound(configured: &str) {
    use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let file = std::path::Path::new(configured.trim().trim_matches('"'));
    if file.is_absolute() && file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("wav")) {
        let file = wide_path(file);
        let _ = unsafe { PlaySoundW(pcwstr(&file), None, SND_ASYNC | SND_FILENAME | SND_NODEFAULT) };
    }
}

pub(crate) fn clipboard_text_up_to(max_units: usize) -> Option<String> {
    let (text, truncated) = clipboard_text_prefix(max_units)?;
    (!truncated).then_some(text)
}

pub(crate) fn clipboard_text_prefix(max_units: usize) -> Option<(String, bool)> {
    unsafe {
        OpenClipboard(None).ok()?;
        let result = (|| {
            let handle = HGLOBAL(GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?.0);
            let units = (GlobalSize(handle) / size_of::<u16>()).min(max_units.saturating_add(1));
            let ptr = GlobalLock(handle).cast::<u16>();
            if ptr.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(ptr, units);
            let text = if let Some(end) = data.iter().position(|&unit| unit == 0) {
                Some((String::from_utf16_lossy(&data[..end]), false))
            } else if data.len() > max_units {
                let end = if max_units != 0 && (0xd800..=0xdbff).contains(&data[max_units - 1])
                    && (0xdc00..=0xdfff).contains(&data[max_units])
                {
                    max_units - 1
                } else {
                    max_units
                };
                Some((String::from_utf16_lossy(&data[..end]), true))
            } else {
                None
            };
            let _ = GlobalUnlock(handle);
            text
        })();
        let _ = CloseClipboard();
        result
    }
}

unsafe fn global_from_bytes(bytes: &[u8]) -> Option<HGLOBAL> {
    unsafe {
        let h = GlobalAlloc(GHND, bytes.len()).ok()?;
        let p = GlobalLock(h) as *mut u8;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return None;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), p, bytes.len());
        let _ = GlobalUnlock(h);
        Some(h)
    }
}

pub(crate) fn set_clipboard_text(owner: Option<HWND>, text: &str) -> Result<(), String> {
    let owner = owner.unwrap_or_else(|| unsafe { GetActiveWindow() });
    if owner.0.is_null() {
        return Err("The clipboard needs an active window.".into());
    }
    let bytes: Vec<_> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    unsafe {
        let memory = global_from_bytes(&bytes).ok_or("Could not allocate clipboard data.")?;
        let result = OpenClipboard(Some(owner)).and_then(|()| {
            let stored = EmptyClipboard()
                .and_then(|()| SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0))));
            let _ = CloseClipboard();
            stored
        });
        if result.is_err() {
            let _ = GlobalFree(Some(memory));
        }
        result.map(|_| ()).map_err(|error| error.to_string())
    }
}

fn file_drop_bytes(paths: &[PathBuf]) -> Vec<u8> {
    let mut data = Vec::new();
    let header = DROPFILES {
        pFiles: std::mem::size_of::<DROPFILES>() as u32,
        pt: POINT { x: 0, y: 0 },
        fNC: false.into(),
        fWide: true.into(),
    };
    let header_bytes =
        unsafe { std::slice::from_raw_parts(&header as *const DROPFILES as *const u8, std::mem::size_of::<DROPFILES>()) };
    data.extend_from_slice(header_bytes);
    for p in paths {
        for u in p.as_os_str().encode_wide().chain(std::iter::once(0)) {
            data.extend_from_slice(&u.to_le_bytes());
        }
    }
    data.extend_from_slice(&[0, 0]);
    data
}

pub fn set_clipboard_files(paths: &[PathBuf], cut: bool) -> Result<(), String> {
    let data = file_drop_bytes(paths);
    let effect = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY | DROPEFFECT_LINK };
    unsafe {
        OpenClipboard(None).map_err(|e| e.to_string())?;
        let result = (|| {
            EmptyClipboard().map_err(|e| e.to_string())?;
            let h = global_from_bytes(&data).ok_or("out of memory")?;
            SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(h.0))).map_err(|e| e.to_string())?;
            let h2 = global_from_bytes(&effect.to_le_bytes()).ok_or("out of memory")?;
            SetClipboardData(drop_effect_format(), Some(HANDLE(h2.0))).map_err(|e| e.to_string())?;
            Ok(())
        })();
        let _ = CloseClipboard();
        result
    }
}

/// Files on the clipboard and whether they were cut (move) rather than copied.
pub fn get_clipboard_files() -> Option<(Vec<PathBuf>, bool)> {
    unsafe {
        IsClipboardFormatAvailable(CF_HDROP.0 as u32).ok()?;
        OpenClipboard(None).ok()?;
        let result = (|| {
            let h = GetClipboardData(CF_HDROP.0 as u32).ok()?;
            let hdrop = HDROP(h.0);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            let mut files = Vec::new();
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(hdrop, i, Some(&mut buf));
                files.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
            }
            let mut cut = false;
            if let Ok(h) = GetClipboardData(drop_effect_format()) {
                let p = GlobalLock(HGLOBAL(h.0)) as *const u32;
                if !p.is_null() {
                    cut = *p & DROPEFFECT_MOVE != 0 && *p & DROPEFFECT_COPY == 0;
                    let _ = GlobalUnlock(HGLOBAL(h.0));
                }
            }
            Some((files, cut))
        })();
        let _ = CloseClipboard();
        result
    }
}

// ---------------------------------------------------------------------------
// Keyboard hook on the main window.
//
// egui-winit maps NumpadAdd/NumpadSubtract to the same keys as the main
// keyboard and turns Ctrl+C/X/V and Shift+Delete into clipboard events
// (with no paste event when the clipboard holds files). Total Commander gives these keys
// file-panel meanings, so we intercept them natively while the file panel
// has the keyboard.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawKey {
    pub vk: u16,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl RawKey {
    pub(crate) const MENU_TOGGLE: Self = Self { vk: VK_MENU.0, ctrl: false, shift: false, alt: false };
    pub(crate) const BROWSER_BACK: Self = Self { vk: VK_BROWSER_BACK.0, ctrl: false, shift: false, alt: false };
    pub(crate) const BROWSER_FORWARD: Self = Self { vk: VK_BROWSER_FORWARD.0, ctrl: false, shift: false, alt: false };

    pub fn is_shift_delete(self) -> bool {
        self.vk == VK_DELETE.0 && self.shift && !self.ctrl && !self.alt
    }

    pub fn numpad_symbol(self) -> Option<&'static str> {
        match self.vk {
            VK_NUM_PLUS => Some("+"),
            VK_NUM_MINUS => Some("-"),
            VK_NUM_STAR => Some("*"),
            VK_NUM_SLASH => Some("/"),
            _ => None,
        }
    }
}

pub const VK_NUM_PLUS: u16 = VK_ADD.0;
pub const VK_NUM_MINUS: u16 = VK_SUBTRACT.0;
pub const VK_NUM_STAR: u16 = VK_MULTIPLY.0;
pub const VK_NUM_SLASH: u16 = VK_DIVIDE.0;

/// Set by the app every frame: true while keys belong to the file panel.
pub static PANEL_KEYS: AtomicBool = AtomicBool::new(false);
static SWALLOW_CHAR: AtomicBool = AtomicBool::new(false);
static BARE_ALT: AtomicBool = AtomicBool::new(false);
static RAW_KEYS: Mutex<Vec<RawKey>> = Mutex::new(Vec::new());
static EGUI_CTX: OnceLock<egui::Context> = OnceLock::new();

thread_local! {
    static TITLE_BAR_PRESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static DRIVE_CHANGE: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
    static LIVE_RESIZE: std::cell::Cell<Option<LiveResize>> = const { std::cell::Cell::new(None) };
}

#[derive(Clone, Copy)]
struct LiveResize {
    pending: Option<LPARAM>,
    last_paint: std::time::Instant,
}

pub(crate) fn take_drive_change() -> Option<u32> {
    DRIVE_CHANGE.take()
}

unsafe fn drive_change(event: u32, data: LPARAM) -> Option<u32> {
    match event {
        DBT_DEVNODES_CHANGED | DBT_DEVICEARRIVAL => Some(0),
        DBT_DEVICEREMOVECOMPLETE => {
            // This pointer belongs to the message and must not escape the callback.
            let header = unsafe { (data.0 as *const DEV_BROADCAST_HDR).as_ref() };
            let removed = header.filter(|header| header.dbch_devicetype == DBT_DEVTYP_VOLUME
                && header.dbch_size as usize >= size_of::<DEV_BROADCAST_VOLUME>())
                .map_or(0, |_| unsafe { (*(data.0 as *const DEV_BROADCAST_VOLUME)).dbcv_unitmask });
            Some(removed)
        }
        _ => None,
    }
}

#[test]
fn drive_change_uses_only_completed_volume_removals_to_invalidate_letters() {
    use windows::Win32::UI::WindowsAndMessaging::DBT_DEVICEQUERYREMOVE;

    let mut volume = DEV_BROADCAST_VOLUME {
        dbcv_size: size_of::<DEV_BROADCAST_VOLUME>() as u32,
        dbcv_devicetype: DBT_DEVTYP_VOLUME.0,
        dbcv_unitmask: (1 << 5) | (1 << 25),
        ..Default::default()
    };
    let data = LPARAM((&mut volume as *mut DEV_BROADCAST_VOLUME) as isize);
    unsafe {
        assert_eq!(drive_change(DBT_DEVICEQUERYREMOVE, data), None);
        assert_eq!(drive_change(DBT_DEVICEARRIVAL, data), Some(0));
        assert_eq!(drive_change(DBT_DEVICEREMOVECOMPLETE, data), Some(volume.dbcv_unitmask));
        assert_eq!(drive_change(DBT_DEVNODES_CHANGED, LPARAM(0)), Some(0));
    }
    volume.dbcv_size = size_of::<DEV_BROADCAST_HDR>() as u32;
    let data = LPARAM((&volume as *const DEV_BROADCAST_VOLUME) as isize);
    assert_eq!(unsafe { drive_change(DBT_DEVICEREMOVECOMPLETE, data) }, Some(0));
}

pub(crate) fn take_title_bar_press() -> bool {
    TITLE_BAR_PRESS.replace(false)
}

/// Queues a key as if it came from the keyboard hook (scripted tests).
pub fn push_raw_key(k: RawKey) {
    RAW_KEYS.lock().unwrap().push(k);
}

pub fn take_raw_keys() -> Vec<RawKey> {
    std::mem::take(&mut *RAW_KEYS.lock().unwrap())
}

fn down(vk: u16) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

pub fn shift_down() -> bool {
    down(VK_SHIFT.0)
}

pub fn right_button_down() -> bool {
    down(windows::Win32::UI::Input::KeyboardAndMouse::VK_RBUTTON.0)
}

fn browser_app_command(lparam: LPARAM) -> Option<RawKey> {
    let command = (lparam.0 as u32 >> 16) & !FAPPCOMMAND_MASK;
    if command == APPCOMMAND_BROWSER_BACKWARD.0 {
        Some(RawKey::BROWSER_BACK)
    } else if command == APPCOMMAND_BROWSER_FORWARD.0 {
        Some(RawKey::BROWSER_FORWARD)
    } else {
        None
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    // Owner-drawn shell submenus ("Send to", "Open with") need these messages.
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        if let Some(r) = forward_menu_msg(msg, wparam, lparam) {
            return r;
        }
    }
    if matches!(msg, WM_NCLBUTTONDOWN | WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP)
        && lister_menu::is_attached(hwnd)
    {
        return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
    }
    match msg {
        WM_ENTERSIZEMOVE => {
            LIVE_RESIZE.set(Some(LiveResize { pending: None, last_paint: std::time::Instant::now() }));
        }
        WM_SIZE | WM_PAINT => {
            let Some(mut resize) = LIVE_RESIZE.get() else {
                return unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            };
            // eframe paints synchronously on resize. Coalesce intermediate sizes
            // until the next paint, with a fallback if input starves WM_PAINT.
            if msg == WM_SIZE {
                if wparam.0 == SIZE_RESTORED as usize && lparam.0 & 0xffff != 0 && lparam.0 >> 16 != 0
                    && resize.last_paint.elapsed() < std::time::Duration::from_millis(32)
                    && unsafe { RedrawWindow(Some(hwnd), None, None, RDW_INTERNALPAINT).as_bool() }
                {
                    resize.pending = Some(lparam);
                    LIVE_RESIZE.set(Some(resize));
                    return LRESULT(0);
                }
                resize.pending = None;
                LIVE_RESIZE.set(Some(resize));
            }
            let result = if let Some(size) = resize.pending.take() {
                LIVE_RESIZE.set(Some(resize));
                // Deliver the size *as* this paint. No second resize on mouse up.
                unsafe {
                    let _ = ValidateRect(Some(hwnd), None);
                    DefSubclassProc(hwnd, WM_SIZE, WPARAM(SIZE_RESTORED as usize), size)
                }
            } else {
                unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
            };
            if let Some(mut resize) = LIVE_RESIZE.get() {
                resize.last_paint = std::time::Instant::now();
                LIVE_RESIZE.set(Some(resize));
            }
            return result;
        }
        WM_EXITSIZEMOVE => {
            if let Some(size) = LIVE_RESIZE.take().and_then(|resize| resize.pending) {
                unsafe { DefSubclassProc(hwnd, WM_SIZE, WPARAM(SIZE_RESTORED as usize), size); }
            }
        }
        WM_DEVICECHANGE => {
            if let Some(removed) = unsafe { drive_change(wparam.0 as u32, lparam) } {
                DRIVE_CHANGE.set(Some(DRIVE_CHANGE.get().unwrap_or_default() | removed));
                if let Some(ctx) = EGUI_CTX.get() { ctx.request_repaint(); }
            }
        }
        WM_NCLBUTTONDOWN if wparam.0 == HTCAPTION as usize => {
            BARE_ALT.store(false, Ordering::Relaxed);
            TITLE_BAR_PRESS.set(true);
            // Render before Windows enters the modal window-move loop.
            unsafe { let _ = RedrawWindow(Some(hwnd), None, None, RDW_INTERNALPAINT | RDW_UPDATENOW); }
        }
        WM_APPCOMMAND => {
            // Some mouse drivers send this directly instead of an XBUTTON event.
            if let Some(key) = browser_app_command(lparam) {
                push_raw_key(key);
                if let Some(ctx) = EGUI_CTX.get() {
                    ctx.request_repaint();
                }
                return LRESULT(1);
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            SWALLOW_CHAR.store(false, Ordering::Relaxed);
            let vk = wparam.0 as u16;
            let repeat = lparam.0 & (1 << 30) != 0;
            // Only Windows can distinguish a held key after the shell menu takes key-up.
            if repeat && (vk == VK_APPS.0 || vk == VK_F10.0) {
                return LRESULT(0);
            }
            if vk != VK_MENU.0 || !repeat {
                BARE_ALT.store(vk == VK_MENU.0 && !down(VK_CONTROL.0) && !down(VK_SHIFT.0), Ordering::Relaxed);
            }
            if PANEL_KEYS.load(Ordering::Relaxed) {
                let key = RawKey { vk, ctrl: down(VK_CONTROL.0), shift: down(VK_SHIFT.0), alt: down(VK_MENU.0) };
                let numpad = key.numpad_symbol().is_some();
                let clip = key.ctrl && !key.alt && matches!(vk, 0x43 | 0x58 | 0x56); // C X V
                let shift_delete = key.is_shift_delete();
                // A held Delete key must not reopen the confirmation after it is dismissed.
                if shift_delete && repeat {
                    return LRESULT(0);
                }
                if numpad || clip || shift_delete {
                    push_raw_key(key);
                    SWALLOW_CHAR.store(numpad || clip, Ordering::Relaxed);
                    if let Some(ctx) = EGUI_CTX.get() {
                        ctx.request_repaint();
                    }
                    return LRESULT(0);
                }
            }
        }
        WM_CHAR | WM_SYSCHAR if SWALLOW_CHAR.swap(false, Ordering::Relaxed) => return LRESULT(0),
        WM_KEYUP | WM_SYSKEYUP => {
            let vk = wparam.0 as u16;
            // egui exposes Alt as a modifier, so a press and release between frames
            // would otherwise be invisible to the menu bar.
            if vk == VK_MENU.0 && BARE_ALT.swap(false, Ordering::Relaxed) {
                push_raw_key(RawKey::MENU_TOGGLE);
                if let Some(ctx) = EGUI_CTX.get() {
                    ctx.request_repaint();
                }
            }
            if PANEL_KEYS.load(Ordering::Relaxed)
                && (vk == VK_ADD.0 || vk == VK_SUBTRACT.0 || vk == VK_MULTIPLY.0 || vk == VK_DIVIDE.0)
            {
                return LRESULT(0);
            }
        }
        WM_KILLFOCUS | WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
            BARE_ALT.store(false, Ordering::Relaxed);
        }
        // Alt or F10 alone would enter the (invisible) system menu loop and
        // freeze rendering; keep Alt+Space working.
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) == 0xF100 && lparam.0 == 0 => return LRESULT(0),
        _ => {}
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

pub fn install_key_hook(hwnd: HWND, ctx: &egui::Context) {
    let _ = EGUI_CTX.set(ctx.clone());
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(subclass_proc), 0x4D43, 0);
    }
}

/// Main window handle from the eframe creation context.
pub fn hwnd_of(handle: &impl raw_window_handle::HasWindowHandle) -> Option<HWND> {
    match handle.window_handle().ok()?.as_raw() {
        raw_window_handle::RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut c_void)),
        _ => None,
    }
}

/// Fits the hidden main window, including decorations, in its monitor's work area.
pub fn fit_startup_window(hwnd: HWND, center: bool) {
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromRect};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos};

    let mut bounds = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut bounds) }.is_err() {
        return;
    }
    // Both rectangles are in screen pixels, independent of egui's scale factor.
    let monitor = unsafe { MonitorFromRect(&bounds, MONITOR_DEFAULTTONULL) };
    let detached = monitor.is_invalid();
    let monitor = if detached { unsafe { MonitorFromRect(&bounds, MONITOR_DEFAULTTOPRIMARY) } } else { monitor };
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return;
    }
    if let Some(fit) = fit_window_to_work_area(bounds, info.rcWork, center || detached).filter(|fit| *fit != bounds) {
        let _ = unsafe {
            SetWindowPos(hwnd, None, fit.left, fit.top, fit.right - fit.left, fit.bottom - fit.top, SWP_NOACTIVATE | SWP_NOZORDER)
        };
    }
}

fn fit_window_to_work_area(bounds: RECT, work: RECT, center: bool) -> Option<RECT> {
    let width = (bounds.right - bounds.left).min(work.right - work.left);
    let height = (bounds.bottom - bounds.top).min(work.bottom - work.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let place = |start: i32, min: i32, max: i32, size: i32| {
        if center { min + (max - min - size) / 2 } else { start.clamp(min, max - size) }
    };
    let left = place(bounds.left, work.left, work.right, width);
    let top = place(bounds.top, work.top, work.bottom, height);
    Some(RECT { left, top, right: left + width, bottom: top + height })
}

/// Dark or light title bar (Windows 10 1809+).
pub fn set_dark_title_bar(hwnd: HWND, dark: bool) {
    use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
    let value: i32 = dark as i32;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &value as *const i32 as *const c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn set_dark_title_bar_by_title(title: &str, dark: bool) {
    for_each_owned_window(title, |hwnd| set_dark_title_bar(hwnd, dark));
}

/// Overrides the caption background and text together, or restores Windows colors.
pub fn set_title_bar_by_title(title: &str, dark: bool, colors: Option<(egui::Color32, egui::Color32)>) {
    use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_COLOR_DEFAULT, DWMWA_TEXT_COLOR, DwmSetWindowAttribute};

    let color_ref = |color: egui::Color32| u32::from_le_bytes([color.r(), color.g(), color.b(), 0]);
    let (background, text) = colors.map_or((DWMWA_COLOR_DEFAULT, DWMWA_COLOR_DEFAULT), |(bg, fg)| (color_ref(bg), color_ref(fg)));
    for_each_owned_window(title, |hwnd| {
        set_dark_title_bar(hwnd, dark);
        for (attr, color) in [(DWMWA_CAPTION_COLOR, background), (DWMWA_TEXT_COLOR, text)] {
            unsafe {
                let _ = DwmSetWindowAttribute(hwnd, attr, (&raw const color).cast(), size_of::<u32>() as u32);
            }
        }
    });
}

/// Child viewports lack a native handle. Limit title matches to this process.
fn for_each_owned_window(title: &str, mut apply: impl FnMut(HWND)) {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};
    let title = wide(title);
    let mut after = None;
    unsafe {
        while let Ok(hwnd) = FindWindowExW(None, after, PCWSTR::null(), pcwstr(&title)) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() {
                apply(hwnd);
            }
            after = Some(hwnd);
        }
    }
}

pub(crate) fn owned_window(title: &str) -> Option<HWND> {
    let mut found = None;
    for_each_owned_window(title, |window| found = Some(window));
    found
}

/// Starts a program without blocking; console programs get their own console.
pub fn spawn_detached(program: &str, args_raw: &str, dir: Option<&Path>) -> std::io::Result<()> {
    const CREATE_NEW_CONSOLE: u32 = 0x10;
    spawn_with_flags(program, args_raw, dir, CREATE_NEW_CONSOLE)
}

/// Like [`spawn_detached`], but a console program gets no window.
pub fn spawn_hidden(program: &str, args_raw: &str, dir: Option<&Path>) -> std::io::Result<()> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    spawn_with_flags(program, args_raw, dir, CREATE_NO_WINDOW)
}

fn spawn_with_flags(program: &str, args_raw: &str, dir: Option<&Path>, flags: u32) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    command_with_raw_args(Path::new(program), args_raw, dir).creation_flags(flags).spawn().map(|_| ())
}

pub fn is_long_path(path: &Path) -> bool {
    path.as_os_str().encode_wide().count() >= MAX_PATH as usize
}

/// Starts a fully qualified executable without the shell's path parsing.
/// The returned process handle can be used to clean up temporary arguments.
pub fn spawn_executable(program: &Path, args_raw: &str, dir: Option<&Path>, show: u16) -> std::io::Result<isize> {
    use std::os::windows::io::IntoRawHandle;
    use std::os::windows::process::CommandExt;
    use windows::Win32::System::Threading::CREATE_NEW_CONSOLE;

    let short_dir = dir.filter(|p| is_long_path(p)).map(short_working_directory).transpose()?;
    let dir = short_dir.as_deref().or(dir);
    let child = command_with_raw_args(program, args_raw, dir).creation_flags(CREATE_NEW_CONSOLE.0).show_window(show).spawn()?;
    Ok(child.into_raw_handle() as isize)
}

fn short_working_directory(path: &Path) -> std::io::Result<PathBuf> {
    // CreateProcessW limits the working directory to MAX_PATH.
    let full = wide_path(&path.canonicalize()?);
    let mut buffer = [0; MAX_PATH as usize + 8]; // Allow for a verbatim path prefix.
    let len = unsafe { GetShortPathNameW(pcwstr(&full), Some(&mut buffer)) } as usize;
    if (1..buffer.len()).contains(&len) {
        let short = crate::vfs::normalize_dir(Path::new(&OsString::from_wide(&buffer[..len])));
        if short.is_absolute() && !is_long_path(&short) {
            return Ok(short);
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("Windows cannot start a process with this Start path. Select a shorter working directory: {}", path.display())))
}

fn command_with_raw_args(program: &Path, args_raw: &str, dir: Option<&Path>) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new(program);
    if !args_raw.is_empty() {
        cmd.raw_arg(args_raw);
    }
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd
}

/// Whether an executable is a Windows (GUI) program rather than a console
/// program, from the subsystem field of its PE header.
pub fn exe_is_gui(path: &Path) -> Option<bool> {
    use std::io::Read;
    let mut head = vec![0u8; 4096];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    head.truncate(n);
    let u32_at = |o: usize| head.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if head.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32_at(0x3C)? as usize;
    if head.get(pe..pe + 4)? != b"PE\0\0" {
        return None;
    }
    // The optional header follows the 20-byte file header; Subsystem is at
    // offset 68 in both its 32- and 64-bit layouts.
    let sub = head.get(pe + 24 + 68..pe + 24 + 70)?;
    match u16::from_le_bytes([sub[0], sub[1]]) {
        2 => Some(true),
        3 => Some(false),
        _ => None,
    }
}

/// Whether a batch file only starts Windows programs, like VS Code's
/// `code.cmd`. Total Commander opens such commands without a console window
/// showing up. Anything that runs a console program (`node`, `python`, an
/// unknown `%var%`) or waits for input keeps its console.
pub fn batch_starts_gui_only(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else { return false };
    if bytes.len() > 64 * 1024 {
        return false;
    }
    let text = String::from_utf8_lossy(&bytes);
    let dir = path.parent().map(|d| format!("{}\\", d.display())).unwrap_or_default();
    let mut found_gui = false;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('@').trim();
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("rem ") || lower.starts_with("::") {
            continue;
        }
        if lower.starts_with("pause") || lower.contains("set /p") || lower.starts_with("choice") {
            return false;
        }
        for exe in exe_tokens(line) {
            let resolved = exe.replace("%~dp0", &dir).replace("%~DP0", &dir);
            if resolved.contains('%') || resolved.contains('!') {
                return false;
            }
            let p = if resolved.contains('\\') || resolved.contains('/') { Some(PathBuf::from(&resolved)) } else { find_on_path(&resolved, None) };
            match p.and_then(|p| exe_is_gui(&p)) {
                Some(true) => found_gui = true,
                _ => return false,
            }
        }
    }
    found_gui
}

/// The `.exe` names mentioned on a batch file line, quoted or bare.
fn exe_tokens(line: &str) -> Vec<String> {
    let lower = line.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = lower[from..].find(".exe") {
        let end = from + i + 4;
        let at_boundary = lower[end..].chars().next().is_none_or(|c| c == '"' || c.is_whitespace());
        if at_boundary {
            let before = &line[..from + i];
            let start = match before.rfind('"') {
                // Inside quotes: the token starts after the opening quote.
                Some(q) if before[..q].matches('"').count() % 2 == 0 => q + 1,
                _ => before.rfind(|c: char| c.is_whitespace() || c == '=' || c == '(').map_or(0, |j| j + 1),
            };
            // `set "var=C:\x.exe"` quotes the whole assignment.
            let token = &line[start..end];
            out.push(token.rsplit_once('=').map_or(token, |(_, path)| path).to_string());
        }
        from = end;
    }
    out
}

/// Finds an executable on PATH using PATHEXT, like cmd.exe does.
pub fn find_on_path(name: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let exts: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|e| !e.is_empty())
        .map(|e| e.to_ascii_lowercase())
        .collect();
    let has_ext = Path::new(name).extension().is_some();
    let try_dir = |dir: &Path| -> Option<PathBuf> {
        let base = dir.join(name);
        if has_ext && base.is_file() {
            return Some(base);
        }
        exts.iter().map(|e| dir.join(format!("{name}{e}"))).find(|p| p.is_file())
    };
    if name.contains('\\') || name.contains('/') {
        let p = Path::new(name);
        if has_ext && p.is_file() {
            return Some(p.to_path_buf());
        }
        return exts.iter().map(|e| PathBuf::from(format!("{name}{e}"))).find(|p| p.is_file());
    }
    if let Some(c) = cwd {
        if let Some(p) = try_dir(c) {
            return Some(p);
        }
    }
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|d| try_dir(&d))
}

// ---------------------------------------------------------------------------
// Explorer context menu (right click / Shift+F10)

const NEW_MENU_FIRST: u32 = 0x4000;
const SHELL_MENU_LAST: u32 = 0x7fff;

struct ActiveMenu {
    item: IContextMenu,
    new: Option<(IContextMenu, HMENU)>,
}

enum MenuSupplement<'a> {
    None,
    FileActions(&'a [&'a str]),
    Directory(Option<&'a IContextMenu>),
    NewOnly,
}

thread_local! {
    static ACTIVE_MENU: std::cell::RefCell<Option<ActiveMenu>> = const { std::cell::RefCell::new(None) };
}

fn is_new_menu_command(id: u32) -> bool {
    (NEW_MENU_FIRST..=SHELL_MENU_LAST).contains(&id)
}

fn forward_menu_msg(msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT};
    use windows::Win32::UI::Shell::{IContextMenu2, IContextMenu3};
    use windows::core::Interface;
    let cm = ACTIVE_MENU.with(|m| {
        let m = m.borrow();
        let active = m.as_ref()?;
        if let Some((new, submenu)) = &active.new {
            let for_new = match msg {
                WM_INITMENUPOPUP => wparam.0 == submenu.0 as usize,
                WM_MENUCHAR => lparam.0 == submenu.0 as isize,
                WM_DRAWITEM if wparam.0 == 0 && lparam.0 != 0 => {
                    is_new_menu_command(unsafe { (*(lparam.0 as *const DRAWITEMSTRUCT)).itemID })
                }
                WM_MEASUREITEM if wparam.0 == 0 && lparam.0 != 0 => {
                    is_new_menu_command(unsafe { (*(lparam.0 as *const MEASUREITEMSTRUCT)).itemID })
                }
                _ => false,
            };
            if for_new {
                return Some(new.clone());
            }
        }
        Some(active.item.clone())
    })?;
    if let Ok(cm3) = cm.cast::<IContextMenu3>() {
        let mut res = LRESULT(0);
        unsafe { cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut res)) }.ok().map(|()| res)
    } else {
        let cm2 = cm.cast::<IContextMenu2>().ok()?;
        unsafe { cm2.HandleMenuMsg(msg, wparam, lparam) }.ok().map(|()| LRESULT(0))
    }
}

pub enum MenuOutcome {
    Cancelled,
    Invoked,
    OpenInPanel,
    /// The user picked "Rename"; the file manager renames inline itself.
    Rename,
    FileAction(usize),
}

/// Resolves files of one folder to shell items and calls `f` with the
/// parent folder and the child item ids (freed afterwards).
fn with_shell_items<R>(
    paths: &[PathBuf],
    f: impl FnOnce(&windows::Win32::UI::Shell::IShellFolder, &[*const windows::Win32::UI::Shell::Common::ITEMIDLIST]) -> windows::core::Result<R>,
) -> Result<R, String> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{ILFindLastID, ILFree, IShellFolder, SHBindToParent, SHParseDisplayName};
    if paths.is_empty() {
        return Err("nothing selected".into());
    }
    unsafe {
        let mut pidls: Vec<*mut ITEMIDLIST> = Vec::new();
        for p in paths {
            let w = wide_path(p);
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if let Err(e) = SHParseDisplayName(pcwstr(&w), None, &mut pidl, 0, None) {
                for q in &pidls {
                    ILFree(Some(*q));
                }
                return Err(format!("{}: {}", p.display(), e.message()));
            }
            pidls.push(pidl);
        }
        let result = (|| {
            let folder: IShellFolder = SHBindToParent(pidls[0], None)?;
            let children: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| ILFindLastID(p) as *const ITEMIDLIST).collect();
            f(&folder, &children)
        })();
        for p in pidls {
            ILFree(Some(p));
        }
        result.map_err(|e| e.message())
    }
}

/// True when the mouse cursor is outside the window (drag leaving the app).
pub fn cursor_outside(hwnd: HWND) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetWindowRect};
    let mut pt = POINT::default();
    let mut r = RECT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_err() || GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
    }
    pt.x < r.left || pt.x >= r.right || pt.y < r.top || pt.y >= r.bottom
}

#[windows_core::implement(windows::Win32::System::Ole::IDropSource)]
struct RightDrag;

impl windows::Win32::System::Ole::IDropSource_Impl for RightDrag_Impl {
    fn QueryContinueDrag(&self, escape: windows_core::BOOL, keys: windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS) -> windows_core::HRESULT {
        use windows::Win32::{Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, S_OK}, System::SystemServices::{MK_LBUTTON, MK_RBUTTON}};
        if escape.as_bool() || keys.contains(MK_LBUTTON) { DRAGDROP_S_CANCEL }
        else if keys.contains(MK_RBUTTON) { S_OK }
        else { DRAGDROP_S_DROP }
    }

    fn GiveFeedback(&self, _: windows::Win32::System::Ole::DROPEFFECT) -> windows_core::HRESULT {
        windows::Win32::Foundation::DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[test]
fn right_drag_requires_right_release_and_honors_cancel() {
    use windows::Win32::{Foundation::{DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, S_OK}, System::{Ole::IDropSource, SystemServices::{MK_SHIFT, MK_RBUTTON}}};
    let source: IDropSource = RightDrag.into();
    unsafe {
        assert_eq!(source.QueryContinueDrag(false, MK_RBUTTON | MK_SHIFT), S_OK);
        assert_eq!(source.QueryContinueDrag(false, MK_SHIFT), DRAGDROP_S_DROP);
        assert_eq!(source.QueryContinueDrag(true, MK_RBUTTON), DRAGDROP_S_CANCEL);
    }
}

fn drag_data(hwnd: HWND, paths: &[PathBuf]) -> Result<windows::Win32::System::Com::IDataObject, String> {
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{BHID_DataObject, ILFree, SHCreateShellItemArrayFromIDLists, SHParseDisplayName};

    if paths.windows(2).all(|pair| pair[0].parent() == pair[1].parent()) {
        return with_shell_items(paths, |folder, children| unsafe { folder.GetUIObjectOf(hwnd, children, None) });
    }
    let mut ids = Vec::with_capacity(paths.len());
    unsafe {
        let result = (|| {
            for path in paths {
                let name = wide_path(path);
                let mut id: *mut ITEMIDLIST = std::ptr::null_mut();
                SHParseDisplayName(pcwstr(&name), None, &mut id, 0, None)?;
                ids.push(id.cast_const());
            }
            SHCreateShellItemArrayFromIDLists(&ids)?.BindToHandler(None, &BHID_DataObject)
        })();
        for id in ids {
            ILFree(Some(id.cast_mut()));
        }
        result.map_err(|error: windows::core::Error| error.message())
    }
}

/// Drags files out of the window with OLE (to Explorer, browsers, editors).
/// Blocks until the drop; returns the effect the target chose (1 copy, 2 move, 4 link, 0 none).
pub fn drag_files_out(hwnd: HWND, paths: &[PathBuf], right: bool) -> Result<u32, String> {
    let data = drag_data(hwnd, paths)?;
    drag_data_out(hwnd, &data, right, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK)
}

fn drag_data_out(hwnd: HWND, data: &windows::Win32::System::Com::IDataObject, right: bool, effects: u32) -> Result<u32, String> {
    use windows::Win32::System::Ole::{DROPEFFECT, IDropSource};
    use windows::Win32::UI::Shell::SHDoDragDrop;
    let source: Option<IDropSource> = right.then(|| RightDrag.into());
    unsafe { SHDoDragDrop(Some(hwnd), data, source.as_ref(), DROPEFFECT(effects)) }
        .map(|effect| effect.0).map_err(|error| error.message())
}

/// Shows the Explorer context menu for items that share one parent folder.
/// `client_pt` is in physical pixels relative to the window's client area;
/// `None` uses the mouse position.
pub fn shell_context_menu(hwnd: HWND, paths: &[PathBuf], client_pt: Option<(i32, i32)>, extended: bool) -> Result<MenuOutcome, String> {
    shell_context_menu_with_actions(hwnd, paths, client_pt, extended, false, &[])
}

pub(crate) fn shell_context_menu_with_actions(hwnd: HWND, paths: &[PathBuf], client_pt: Option<(i32, i32)>, extended: bool,
    open_in_panel: bool, labels: &[&str],
) -> Result<MenuOutcome, String> {
    use windows::Win32::UI::Shell::{CMF_CANRENAME, IContextMenu};
    if paths.is_empty() {
        return Ok(MenuOutcome::Cancelled);
    }
    with_shell_items(paths, |folder, children| unsafe {
        let cm: IContextMenu = folder.GetUIObjectOf(hwnd, children, None)?;
        track_shell_menu(hwnd, &cm, client_pt, shell_menu_flags(extended) | CMF_CANRENAME, TPM_TOPALIGN, open_in_panel, MenuSupplement::FileActions(labels))
    })
}

/// Shows the Shell item menu for a directory or drive root, with the directory's New submenu.
pub fn shell_directory_menu(hwnd: HWND, dir: &Path, client_pt: Option<(i32, i32)>, extended: bool) -> Result<MenuOutcome, String> {
    let flags = shell_menu_flags(extended);
    if let Ok(Some(outcome)) = with_shell_items(&[dir.to_owned()], |folder, children| unsafe {
        let Ok(item) = folder.GetUIObjectOf::<IContextMenu>(hwnd, children, None) else {
            return Ok(None);
        };
        let new = folder_view_menu(hwnd, dir, true).ok();
        let supplement = MenuSupplement::Directory(new.as_ref().map(|(menu, _)| menu));
        Ok(Some(track_shell_menu(hwnd, &item, client_pt, flags, TPM_TOPALIGN, false, supplement)))
    }) {
        return outcome.map_err(|e| e.message());
    }
    let (background, _site) = folder_view_menu(hwnd, dir, false)?;
    unsafe { track_shell_menu(hwnd, &background, client_pt, flags, TPM_TOPALIGN, false, MenuSupplement::None) }
        .map_err(|e| e.message())
}

pub(crate) fn shell_new_menu(hwnd: HWND, dir: &Path, client_pt: (i32, i32)) -> Result<MenuOutcome, String> {
    let (new, _site) = folder_view_menu(hwnd, dir, true)?;
    unsafe { track_shell_menu(hwnd, &new, Some(client_pt), shell_menu_flags(false), TPM_TOPALIGN, false, MenuSupplement::NewOnly) }
        .map_err(|error| error.message())
}

/// Shows the Windows Recycle Bin menu above the Delete button.
pub fn shell_recycle_bin_menu(hwnd: HWND, client_pt: (i32, i32), extended: bool) -> Result<(), String> {
    let cm = recycle_bin_menu(hwnd).map_err(|e| e.message())?;
    unsafe { track_shell_menu(hwnd, &cm, Some(client_pt), shell_menu_flags(extended), TPM_BOTTOMALIGN, false, MenuSupplement::None) }.map(|_| ()).map_err(|e| e.message())
}

fn recycle_bin_menu(hwnd: HWND) -> windows::core::Result<windows::Win32::UI::Shell::IContextMenu> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_RecycleBinFolder, IShellFolder, SHBindToParent, SHGetKnownFolderIDList};
    unsafe {
        let pidl = SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None)?;
        let mut child = std::ptr::null_mut();
        let result = SHBindToParent::<IShellFolder>(pidl, Some(&mut child))
            .and_then(|parent| parent.GetUIObjectOf(hwnd, &[child.cast_const()], None));
        CoTaskMemFree(Some(pidl.cast()));
        result
    }
}

fn folder_view_menu(hwnd: HWND, dir: &Path, new_only: bool) -> Result<(IContextMenu, Option<menu_site::MenuSiteRegistration>), String> {
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IDataObject};
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::{CLSID_NewMenu, ILFree, IShellExtInit, IShellFolder, SHBindToObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName};
    use windows::core::Interface;
    unsafe {
        let w = wide_path(dir);
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(pcwstr(&w), None, &mut pidl, 0, None).map_err(|e| format!("{}: {}", dir.display(), e.message()))?;
        let result = (|| -> windows::core::Result<_> {
            let folder: IShellFolder = SHBindToObject(None, pidl, None)?;
            let menu: IContextMenu = if new_only {
                let new: IContextMenu = CoCreateInstance(&CLSID_NewMenu, None, CLSCTX_INPROC_SERVER)?;
                new.cast::<IShellExtInit>()?.Initialize(Some(pidl), None::<&IDataObject>, None)?;
                new
            } else {
                folder.CreateViewObject(hwnd)?
            };
            let site = SHCreateShellItemArrayFromIDLists(&[pidl.cast_const()]).ok()
                .and_then(|items| menu_site::MenuSiteRegistration::attach(&menu, hwnd, folder, items));
            Ok((menu, site))
        })();
        ILFree(Some(pidl));
        result.map_err(|e| e.message())
    }
}

fn shell_menu_verb(menu: &IContextMenu, offset: usize) -> Option<String> {
    use windows::Win32::UI::Shell::GCS_VERBW;
    use windows::core::PSTR;
    let mut verb = [0u16; 64];
    unsafe { menu.GetCommandString(offset, GCS_VERBW, None, PSTR(verb.as_mut_ptr().cast()), verb.len() as u32) }.ok()?;
    Some(String::from_utf16_lossy(&verb).trim_end_matches('\0').to_ascii_lowercase())
}

fn populate_directory_menu(menu: HMENU, item: &IContextMenu, new: Option<&IContextMenu>, flags: u32) -> windows::core::Result<Option<HMENU>> {
    use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetMenuItemID, GetSubMenu, MF_BYPOSITION, RemoveMenu};
    let item_last = if new.is_some() { NEW_MENU_FIRST - 1 } else { SHELL_MENU_LAST };
    unsafe { item.QueryContextMenu(menu, 0, 1, item_last, flags) }.ok()?;
    let mut count = unsafe { GetMenuItemCount(Some(menu)) }.max(0);
    let mut position = count;
    for index in (0..count).rev() {
        let id = unsafe { GetMenuItemID(menu, index) };
        if !(1..=item_last).contains(&id) {
            continue;
        }
        match shell_menu_verb(item, (id - 1) as usize).as_deref() {
            // A click in the empty area must not offer to delete the open directory.
            Some("delete" | "rename") => {
                unsafe { RemoveMenu(menu, index as u32, MF_BYPOSITION) }?;
                count -= 1;
                position -= 1;
            }
            Some("properties") => position = index,
            _ => {}
        }
    }
    let Some(new) = new else { return Ok(None) };
    // The New extension owns only the submenu and reserves its own command IDs.
    if unsafe { new.QueryContextMenu(menu, position as u32, NEW_MENU_FIRST, SHELL_MENU_LAST, flags) }.is_err() {
        return Ok(None);
    }
    let end = unsafe { GetMenuItemCount(Some(menu)) };
    Ok((position..position + (end - count).max(0))
        .map(|index| unsafe { GetSubMenu(menu, index) })
        .find(|submenu| !submenu.is_invalid()))
}

fn shell_menu_flags(extended: bool) -> u32 {
    use windows::Win32::UI::Shell::{CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL};
    CMF_NORMAL | CMF_EXPLORE | if extended { CMF_EXTENDEDVERBS } else { 0 }
}

const FILE_ACTION: usize = 0x8000;

fn append_file_actions(menu: HMENU, labels: &[&str]) -> windows::core::Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, MF_SEPARATOR, MF_STRING};
    if !labels.is_empty() {
        unsafe {
            AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
            for (index, label) in labels.iter().enumerate() {
                let label = wide(&label.replace('&', "&&"));
                AppendMenuW(menu, MF_STRING, FILE_ACTION + index, pcwstr(&label))?;
            }
        }
    }
    Ok(())
}

#[test]
fn association_actions_extend_the_native_shell_menu_without_reusing_ids() {
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, GetMenuItemCount, GetMenuItemID, GetMenuStringW, MF_BYCOMMAND};
    use windows::core::Owned;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("Файл с пробелами.txt");
    std::fs::write(&path, "text").unwrap();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
        let result = with_shell_items(&[path], |folder, ids| {
            let item: IContextMenu = folder.GetUIObjectOf(HWND::default(), ids, None)?;
            let menu = Owned::new(CreatePopupMenu()?);
            item.QueryContextMenu(*menu, 0, 1, SHELL_MENU_LAST, shell_menu_flags(false)).ok()?;
            let old_count = GetMenuItemCount(Some(*menu));
            assert!(old_count > 0);
            append_file_actions(*menu, &["Сравнить & открыть", "Проверить"])?;
            assert_eq!(GetMenuItemCount(Some(*menu)), old_count + 3);
            assert_eq!(GetMenuItemID(*menu, old_count + 1), FILE_ACTION as u32);
            assert_eq!(GetMenuItemID(*menu, old_count + 2), FILE_ACTION as u32 + 1);
            let mut label = [0; 128];
            let length = GetMenuStringW(*menu, FILE_ACTION as u32, Some(&mut label), MF_BYCOMMAND) as usize;
            assert_eq!(String::from_utf16_lossy(&label[..length]), "Сравнить && открыть");
            Ok(())
        });
        CoUninitialize();
        result.unwrap();
    }
}

/// Fills a popup menu from `cm`, tracks it at `client_pt` (or the mouse) and
/// runs the chosen command.
unsafe fn track_shell_menu(
    hwnd: HWND, cm: &windows::Win32::UI::Shell::IContextMenu, client_pt: Option<(i32, i32)>, flags: u32, alignment: TRACK_POPUP_MENU_FLAGS,
    open_in_panel: bool, supplement: MenuSupplement<'_>,
) -> windows::core::Result<MenuOutcome> {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::Shell::{
        CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CreatePopupMenu, GetCursorPos, SetForegroundWindow, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
    };
    use windows::core::{Owned, PCSTR};
    const CMIC_MASK_UNICODE: u32 = 0x4000;
    unsafe {
        let menu = Owned::new(CreatePopupMenu()?);
        let new = if let MenuSupplement::Directory(new) = supplement {
            populate_directory_menu(*menu, cm, new, flags)?.zip(new).map(|(submenu, menu)| (menu, submenu))
        } else {
            cm.QueryContextMenu(*menu, 0, 1, SHELL_MENU_LAST, flags).ok()?;
            None
        };
        if let MenuSupplement::FileActions(labels) = supplement {
            append_file_actions(*menu, labels)?;
        }
        let visible = if matches!(supplement, MenuSupplement::NewOnly) {
            use windows::Win32::UI::WindowsAndMessaging::{GetMenuItemCount, GetSubMenu};
            (0..GetMenuItemCount(Some(*menu)))
                .map(|index| (index, GetSubMenu(*menu, index)))
                .find(|(_, submenu)| !submenu.is_invalid())
                .ok_or_else(|| windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL))?
        } else { (-1, *menu) };
        let mut pt = POINT::default();
        match client_pt {
            Some((x, y)) => {
                pt = POINT { x, y };
                let _ = ClientToScreen(hwnd, &mut pt);
            }
            None => GetCursorPos(&mut pt)?,
        }
        // Submenus such as "New" fill themselves through the menu messages
        // the window procedure forwards while this menu is open.
        ACTIVE_MENU.with(|m| *m.borrow_mut() = Some(ActiveMenu {
            item: cm.clone(),
            new: new.map(|(menu, submenu)| (menu.clone(), submenu)),
        }));
        if visible.0 >= 0 {
            let _ = forward_menu_msg(WM_INITMENUPOPUP, WPARAM(visible.1.0 as usize), LPARAM(visible.0 as isize));
        }
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(visible.1, (TPM_RETURNCMD | TPM_RIGHTBUTTON | alignment).0, pt.x, pt.y, hwnd, None).0;
        ACTIVE_MENU.with(|m| *m.borrow_mut() = None);
        let outcome = if cmd >= FILE_ACTION as i32 {
            MenuOutcome::FileAction(cmd as usize - FILE_ACTION)
        } else if cmd > 0 {
            let cmd = cmd as u32;
            let (provider, id) = if let Some((new, _)) = new.filter(|_| is_new_menu_command(cmd)) {
                (new, (cmd - NEW_MENU_FIRST) as usize)
            } else {
                (cm, (cmd - 1) as usize)
            };
            let verb = shell_menu_verb(provider, id);
            if open_in_panel && matches!(verb.as_deref(), Some("open" | "explore")) {
                MenuOutcome::OpenInPanel
            } else if verb.as_deref() == Some("rename") {
                MenuOutcome::Rename
            } else {
                let info = CMINVOKECOMMANDINFOEX {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                    hwnd,
                    lpVerb: PCSTR(id as *const u8),
                    lpVerbW: PCWSTR(id as *const u16),
                    nShow: SW_SHOWNORMAL.0,
                    ptInvoke: pt,
                    ..Default::default()
                };
                provider.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO)?;
                MenuOutcome::Invoked
            }
        } else {
            MenuOutcome::Cancelled
        };
        Ok(outcome)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_resize_delivers_last_size_and_preserves_window_state_changes() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SendMessageW, SIZE_MAXIMIZED, SIZE_MINIMIZED, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::w;
        thread_local! {
            static SIZES: std::cell::RefCell<Vec<(usize, isize)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        unsafe extern "system" fn record(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
            if msg == WM_SIZE { SIZES.with_borrow_mut(|sizes| sizes.push((wp.0, lp.0))); }
            unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
        }
        let hwnd = unsafe {
            let hwnd = CreateWindowExW(Default::default(), w!("STATIC"), w!("Resize test"), WS_OVERLAPPEDWINDOW,
                0, 0, 400, 300, None, None, None, None).unwrap();
            assert!(SetWindowSubclass(hwnd, Some(record), 1, 0).as_bool());
            assert!(SetWindowSubclass(hwnd, Some(subclass_proc), 2, 0).as_bool());
            hwnd
        };
        let send = |msg, kind, value| unsafe { SendMessageW(hwnd, msg, Some(WPARAM(kind)), Some(LPARAM(value))) };
        send(WM_SIZE, 0, 1);
        send(WM_ENTERSIZEMOVE, 0, 0);
        let size = |width| (300isize << 16) | width;
        send(WM_SIZE, 0, size(402));
        send(WM_SIZE, 0, size(403));
        send(WM_PAINT, 0, 0);
        assert!(LIVE_RESIZE.get().unwrap().pending.is_none());
        send(WM_EXITSIZEMOVE, 0, 0);
        assert!(LIVE_RESIZE.get().is_none());
        send(WM_ENTERSIZEMOVE, 0, 0);
        send(WM_SIZE, 0, size(404));
        send(WM_EXITSIZEMOVE, 0, 0);
        send(WM_ENTERSIZEMOVE, 0, 0);
        send(WM_SIZE, 0, size(405));
        send(WM_SIZE, SIZE_MINIMIZED as usize, 0);
        send(WM_SIZE, SIZE_MAXIMIZED as usize, 5);
        send(WM_EXITSIZEMOVE, 0, 0);
        send(WM_SIZE, 0, 6);
        unsafe { DestroyWindow(hwnd).unwrap(); }
        SIZES.with_borrow(|sizes| {
            assert_eq!(sizes.first(), Some(&(0, 1)));
            for width in [403, 404] {
                assert_eq!(sizes.iter().filter(|&&s| s == (0, size(width))).count(), 1);
            }
            assert!(sizes.ends_with(&[(SIZE_MINIMIZED as usize, 0), (SIZE_MAXIMIZED as usize, 5), (0, 6)]));
        });
    }

    #[test]
    fn reads_the_fixed_version_resource_of_a_windows_system_dll() {
        let windows = std::env::var_os("SystemRoot").expect("Windows directory");
        let path = std::path::PathBuf::from(windows).join("System32/kernel32.dll");
        let (version, _) = super::file_version(&path).expect("fixed file version");
        assert!(version >> 16 >= 10);
    }

    use super::*;

    #[test]
    fn dropping_a_shortcut_creates_a_shell_link_without_replacing_one() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("файл с пробелами.txt");
        let link = root.path().join("shortcut.lnk");
        std::fs::write(&target, b"target").unwrap();
        create_shortcut(&target, &link).unwrap();
        let content = std::fs::read(&link).unwrap();
        assert!(content.starts_with(&[0x4c, 0, 0, 0]));
        assert!(create_shortcut(&target, &link).is_err());
        assert_eq!(std::fs::read(&link).unwrap(), content);
        assert_eq!(std::fs::read(&target).unwrap(), b"target");
    }

    #[test]
    fn startup_window_fits_the_work_area_with_its_frame() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        let primary = rect(0, 40, 1920, 1080);
        assert_eq!(fit_window_to_work_area(rect(800, 400, 4600, 2200), primary, false), Some(primary));
        assert_eq!(fit_window_to_work_area(rect(2020, 200, 3120, 1020), primary, true), Some(rect(410, 150, 1510, 970)));
        assert_eq!(fit_window_to_work_area(rect(1000, -25, 2000, 795), primary, false), Some(rect(920, 40, 1920, 860)));

        let secondary = rect(-2560, -200, 0, 1190);
        let saved = rect(-2200, -90, -1000, 850);
        assert_eq!(fit_window_to_work_area(saved, secondary, false), Some(saved));
        assert_eq!(fit_window_to_work_area(saved, RECT::default(), true), None);
    }

    #[test]
    fn starts_an_executable_from_a_long_windows_path() {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows::Win32::Foundation::WAIT_OBJECT_0;
        use windows::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};

        let temp = tempfile::tempdir().unwrap();
        let mut dir = temp.path().to_path_buf();
        while dir.as_os_str().encode_wide().count() < MAX_PATH as usize + 20 {
            dir.push("nested folder with spaces");
        }
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("Test application.exe");
        std::fs::copy(std::env::current_exe().unwrap(), &target).unwrap();

        let args = "--list --exact win::tests::finds_exe_names_on_batch_lines";
        let cwd = match short_working_directory(&dir) {
            Ok(short) => {
                assert_eq!(short.canonicalize().unwrap(), dir.canonicalize().unwrap());
                dir.as_path()
            }
            Err(_) => {
                let err = spawn_executable(&target, args, Some(&dir), 0).unwrap_err();
                assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
                temp.path()
            }
        };
        let raw = spawn_executable(&target, args, Some(cwd), 0).unwrap();
        // The helper transfers ownership of a valid process handle.
        let process = unsafe { OwnedHandle::from_raw_handle(raw as _) };
        let handle = HANDLE(process.as_raw_handle());
        assert_eq!(unsafe { WaitForSingleObject(handle, 15_000) }, WAIT_OBJECT_0);
        let mut exit_code = 0;
        unsafe { GetExitCodeProcess(handle, &mut exit_code) }.unwrap();
        assert_eq!(exit_code, 0);
    }

    #[test]
    fn browser_app_command_decodes_both_directions_and_ignores_other_commands() {
        use windows::Win32::UI::WindowsAndMessaging::FAPPCOMMAND_MOUSE;
        let message = |command: u32| LPARAM(((command | FAPPCOMMAND_MOUSE) << 16 | 0x0008) as isize);
        assert_eq!(browser_app_command(message(APPCOMMAND_BROWSER_BACKWARD.0)), Some(RawKey::BROWSER_BACK));
        assert_eq!(browser_app_command(message(APPCOMMAND_BROWSER_FORWARD.0)), Some(RawKey::BROWSER_FORWARD));
        assert_eq!(browser_app_command(message(3)), None);
    }

    #[test]
    fn finds_exe_names_on_batch_lines() {
        assert_eq!(exe_tokens(r#""%~dp0..\Code.exe" "%~dp0..\res\cli.js" %*"#), vec![r"%~dp0..\Code.exe"]);
        assert_eq!(exe_tokens(r#"IF EXIST "%dp0%\node.exe" ("#), vec![r"%dp0%\node.exe"]);
        assert_eq!(exe_tokens(r"start notepad.exe readme.txt"), vec!["notepad.exe"]);
        assert_eq!(exe_tokens(r#"set "_prog=C:\Tools\a b\x.exe""#), vec![r"C:\Tools\a b\x.exe"]);
        assert!(exe_tokens("echo foo.exec").is_empty());
    }

    #[test]
    fn gui_launcher_batch_files_run_without_console() {
        let sys = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).join("System32");
        assert_eq!(exe_is_gui(&sys.join("notepad.exe")), Some(true));
        assert_eq!(exe_is_gui(&sys.join("cmd.exe")), Some(false));
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let p = dir.path().join(name);
            std::fs::write(&p, text).unwrap();
            p
        };
        // Shaped like VS Code's code.cmd, with notepad standing in for Code.exe.
        let code = write(
            "code.cmd",
            &format!("@echo off\r\nsetlocal\r\nset ELECTRON_RUN_AS_NODE=1\r\n\"{}\" \"%~dp0cli.js\" %*\r\nendlocal\r\n", sys.join("notepad.exe").display()),
        );
        assert!(batch_starts_gui_only(&code));
        std::fs::copy(sys.join("notepad.exe"), dir.path().join("gui.exe")).unwrap();
        assert!(batch_starts_gui_only(&write("rel.cmd", "@\"%~dp0gui.exe\" %*\r\n")));
        // npm shims (codex.cmd) run node through a variable: keep the console.
        assert!(!batch_starts_gui_only(&write("codex.cmd", "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n)\r\n")));
        assert!(!batch_starts_gui_only(&write("console.cmd", &format!("\"{}\" /c dir\r\n", sys.join("cmd.exe").display()))));
        assert!(!batch_starts_gui_only(&write("wait.cmd", &format!("\"{}\"\r\npause\r\n", sys.join("notepad.exe").display()))));
        assert!(!batch_starts_gui_only(&write("plain.bat", "echo hello\r\n")));
    }

    #[test]
    fn shell_data_object_offers_file_drop_format() {
        use windows::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, CoInitializeEx, DVASPECT_CONTENT, FORMATETC, IDataObject, TYMED_HGLOBAL,
        };
        let dir = tempfile::tempdir().unwrap();
        let files: Vec<PathBuf> = ["a.txt", "b.txt"].iter().map(|n| dir.path().join(n)).collect();
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let ok = with_shell_items(&files, |folder, children| unsafe {
            let data: IDataObject = folder.GetUIObjectOf(HWND::default(), children, None)?;
            let fmt = FORMATETC {
                cfFormat: CF_HDROP.0,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            Ok(data.QueryGetData(&fmt).is_ok())
        })
        .unwrap();
        assert!(ok, "shell data object should offer CF_HDROP");
        let sub = dir.path().join("Другая папка");
        std::fs::create_dir(&sub).unwrap();
        let other = sub.join("file.txt");
        std::fs::write(&other, b"other").unwrap();
        let data = drag_data(HWND::default(), &[files[0].clone(), other]).unwrap();
        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        unsafe { data.QueryGetData(&fmt).ok().unwrap() };
        assert!(with_shell_items(&[], |_, _| Ok(())).is_err());
    }

    #[test]
    fn explorer_drop_target_copies_files_from_more_than_one_folder() {
        use windows::Win32::Foundation::POINTL;
        use windows::Win32::System::Ole::{DROPEFFECT, IDropTarget, OleInitialize, OleUninitialize};
        use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON};

        let temp = tempfile::tempdir().unwrap();
        let dirs = ["one", "two", "назначение"].map(|name| temp.path().join(name));
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
        }
        let paths = [dirs[0].join("первый файл.txt"), dirs[1].join("second.txt")];
        for (i, path) in paths.iter().enumerate() {
            std::fs::write(path, [i as u8; 12]).unwrap();
        }
        unsafe {
            OleInitialize(None).unwrap();
            let result = (|| {
                let hwnd = HWND::default();
                let data = drag_data(hwnd, &paths)?;
                with_shell_items(&dirs[2..], |folder, ids| {
                    let target: IDropTarget = folder.GetUIObjectOf(hwnd, ids, None)?;
                    let mut effect = DROPEFFECT(DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK);
                    target.DragEnter(&data, MK_CONTROL | MK_LBUTTON, POINTL::default(), &mut effect)?;
                    assert_eq!(effect.0, DROPEFFECT_COPY);
                    target.Drop(&data, MK_CONTROL, POINTL::default(), &mut effect)?;
                    assert_eq!(effect.0, DROPEFFECT_COPY);
                    Ok(())
                })
            })();
            OleUninitialize();
            result.unwrap();
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        for (i, path) in paths.iter().enumerate() {
            let copy = dirs[2].join(path.file_name().unwrap());
            while !std::fs::read(&copy).is_ok_and(|bytes| bytes == [i as u8; 12]) {
                assert!(std::time::Instant::now() < deadline, "Expected copied fixture {}", copy.display());
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(path.is_file());
        }
    }

    #[test]
    fn windows_recycle_bin_menu_offers_properties() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows::Win32::UI::Shell::GCS_VERBW;
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, GetMenuItemCount, GetMenuItemID};
        use windows::core::{Owned, PSTR};

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let cm = recycle_bin_menu(HWND::default()).unwrap();
            let menu = Owned::new(CreatePopupMenu().unwrap());
            cm.QueryContextMenu(*menu, 0, 1, 0x7FFF, shell_menu_flags(false)).ok().unwrap();
            let has_properties = (0..GetMenuItemCount(Some(*menu))).any(|index| {
                let id = GetMenuItemID(*menu, index);
                let mut verb = [0u16; 64];
                id != 0 && id != u32::MAX
                    && cm.GetCommandString(id as usize - 1, GCS_VERBW, None, PSTR(verb.as_mut_ptr().cast()), verb.len() as u32).is_ok()
                    && String::from_utf16_lossy(&verb).trim_end_matches('\0').eq_ignore_ascii_case("properties")
            });
            assert!(has_properties, "The Windows Recycle Bin menu should expose the Properties command");
        }
    }

    #[test]
    fn folder_background_sharing_submenu() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize, IServiceProvider};
        use windows::Win32::System::Ole::IObjectWithSite;
        use windows::Win32::UI::Shell::{IFolderView, IShellItem, IShellItemArray, SHCreateItemFromParsingName, SICHINT_CANONICAL, SVGIO_SELECTION};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreatePopupMenu, CreateWindowExW, DestroyWindow, GetMenuItemCount, GetMenuStringW, GetSubMenu,
            MF_BYPOSITION, WS_OVERLAPPEDWINDOW,
        };
        use windows::core::{Interface, Owned, w};

        let dir = tempfile::tempdir().unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let hwnd = CreateWindowExW(Default::default(), w!("STATIC"), w!("Shell menu test"), WS_OVERLAPPEDWINDOW,
                0, 0, 180, 90, None, None, None, None).unwrap();
            let (cm, site) = folder_view_menu(hwnd, dir.path(), false).unwrap();
            {
                let provider: IServiceProvider = cm.cast::<IObjectWithSite>().unwrap().GetSite().unwrap();
                let view: IFolderView = provider.QueryService(&IFolderView::IID).unwrap();
                let items: IShellItemArray = view.Items(SVGIO_SELECTION).unwrap();
                let expected: IShellItem = SHCreateItemFromParsingName(pcwstr(&wide_path(dir.path())), None).unwrap();
                assert_eq!(items.GetCount().unwrap(), 1);
                assert_eq!(items.GetItemAt(0).unwrap().Compare(&expected, SICHINT_CANONICAL.0 as u32).unwrap(), 0);
            }
            let menu = Owned::new(CreatePopupMenu().unwrap());
            cm.QueryContextMenu(*menu, 0, 1, 0x7FFF, shell_menu_flags(false)).ok().unwrap();
            let label = |menu, index| {
                let mut buf = [0u16; 128];
                let len = GetMenuStringW(menu, index, Some(&mut buf), MF_BYPOSITION).max(0) as usize;
                String::from_utf16_lossy(&buf[..len]).replace('&', "")
            };
            // Some installations hide this command or use a localized title.
            let observed = (0..GetMenuItemCount(Some(*menu))).find(|&i| label(*menu, i as u32) == "Give access to").map(|i| {
                let sub = GetSubMenu(*menu, i);
                ACTIVE_MENU.with(|active| *active.borrow_mut() = Some(ActiveMenu { item: cm.clone(), new: None }));
                let handled = forward_menu_msg(WM_INITMENUPOPUP, WPARAM(sub.0 as usize), LPARAM(i as isize));
                ACTIVE_MENU.with(|active| *active.borrow_mut() = None);
                let children: Vec<_> = (0..GetMenuItemCount(Some(sub))).map(|j| label(sub, j as u32)).collect();
                (handled, children)
            });
            drop(menu);
            drop(site);
            drop(cm);
            let _ = DestroyWindow(hwnd);
            CoUninitialize();
            if let Some((handled, children)) = observed {
                assert!(handled.is_some() && children.iter().any(|title| !title.is_empty()), "{children:?}");
                println!("Give access to submenu: {children:?}");
            }
        }
    }

    #[test]
    fn directory_context_menu_combines_object_commands_with_new_inside_directory() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        use windows::Win32::UI::Shell::CMINVOKECOMMANDINFO;
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, GetMenuItemCount, GetMenuItemID, GetSubMenu};
        use windows::core::{Owned, PCSTR};

        let parent = tempfile::tempdir().unwrap();
        let dir = parent.path().join("Folder with spaces");
        std::fs::create_dir(&dir).unwrap();
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let hwnd = HWND::default();
            with_shell_items(std::slice::from_ref(&dir), |folder, children| {
                let item: IContextMenu = folder.GetUIObjectOf(hwnd, children, None)?;
                let (new, _site) = folder_view_menu(hwnd, &dir, true).expect("New Shell extension");
                let menu = Owned::new(CreatePopupMenu()?);
                let sub = populate_directory_menu(*menu, &item, Some(&new), shell_menu_flags(false))?
                    .expect("New submenu alongside the item commands");
                let rows = 0..GetMenuItemCount(Some(*menu));
                let item_verbs: Vec<_> = rows.clone().filter_map(|i| {
                    let id = GetMenuItemID(*menu, i);
                    (1..NEW_MENU_FIRST).contains(&id).then(|| shell_menu_verb(&item, (id - 1) as usize)).flatten()
                }).collect();
                assert!(item_verbs.iter().any(|verb| verb == "copy"), "{item_verbs:?}");
                assert!(item_verbs.iter().any(|verb| verb == "properties"), "{item_verbs:?}");
                assert!(item_verbs.iter().all(|verb| verb != "delete" && verb != "rename"), "{item_verbs:?}");

                let position = rows.into_iter().find(|&i| GetSubMenu(*menu, i) == sub).unwrap();
                ACTIVE_MENU.with(|active| *active.borrow_mut() = Some(ActiveMenu {
                    item: item.clone(),
                    new: Some((new.clone(), sub)),
                }));
                let handled = forward_menu_msg(WM_INITMENUPOPUP, WPARAM(sub.0 as usize), LPARAM(position as isize));
                ACTIVE_MENU.with(|active| *active.borrow_mut() = None);
                assert!(handled.is_some());
                let id = (0..GetMenuItemCount(Some(sub))).map(|i| GetMenuItemID(sub, i)).find(|&id| {
                    is_new_menu_command(id) && shell_menu_verb(&new, (id - NEW_MENU_FIRST) as usize).as_deref() == Some("newfolder")
                }).expect("New > Folder command with its own ID");
                new.InvokeCommand(&CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    lpVerb: PCSTR((id - NEW_MENU_FIRST) as usize as *const u8),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                })
            }).unwrap();
            CoUninitialize();
        }
        let created: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()).collect();
        assert!(created.len() == 1 && created[0].is_dir(), "{created:?}");
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
    }

    #[test]
    fn drive_root_context_menu_uses_the_volume_shell_item() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, GetMenuItemCount, GetMenuItemID, GetSubMenu};
        use windows::core::Owned;

        let system_drive = std::env::var("SystemDrive").unwrap();
        let root = PathBuf::from(format!("{system_drive}\\"));
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            with_shell_items(&[root.clone()], |parent, children| {
                let hwnd = HWND::default();
                let item: IContextMenu = parent.GetUIObjectOf(hwnd, children, None)?;
                let (new, _site) = folder_view_menu(hwnd, &root, true).unwrap();
                let menu = Owned::new(CreatePopupMenu()?);
                let submenu = populate_directory_menu(*menu, &item, Some(&new), shell_menu_flags(false))?.unwrap();
                let rows = 0..GetMenuItemCount(Some(*menu));
                assert!(rows.clone().any(|i| GetSubMenu(*menu, i) == submenu));
                assert!(rows.into_iter().any(|i| {
                    let id = GetMenuItemID(*menu, i);
                    (1..NEW_MENU_FIRST).contains(&id)
                        && shell_menu_verb(&item, (id - 1) as usize).as_deref() == Some("properties")
                }));
                Ok(())
            }).unwrap();
            CoUninitialize();
        }
    }

    #[test]
    fn folder_background_menu_creates_new_items() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
        use windows::Win32::UI::Shell::{CMF_EXPLORE, CMF_NORMAL, CMINVOKECOMMANDINFO, GCS_VERBW, IContextMenu3};
        use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, GetMenuItemCount, GetMenuItemID, GetSubMenu};
        use windows::core::{Interface, PCSTR, PSTR};
        let dir = tempfile::tempdir().unwrap();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let (cm, _site) = folder_view_menu(HWND::default(), dir.path(), false).unwrap();
        unsafe {
            let menu = CreatePopupMenu().unwrap();
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL | CMF_EXPLORE).ok().unwrap();
            // Command ids of every submenu item by verb ("NewFolder", ".txt", ...).
            let mut verbs = Vec::new();
            for i in 0..GetMenuItemCount(Some(menu)) {
                let sub = GetSubMenu(menu, i);
                if sub.is_invalid() {
                    continue;
                }
                // Shell submenus are filled when they open (WM_INITMENUPOPUP).
                if let Ok(cm3) = cm.cast::<IContextMenu3>() {
                    let _ = cm3.HandleMenuMsg2(0x0117, WPARAM(sub.0 as usize), LPARAM(i as isize), None);
                }
                for j in 0..GetMenuItemCount(Some(sub)) {
                    let id = GetMenuItemID(sub, j);
                    if id == 0 || id == u32::MAX {
                        continue; // separator or nested submenu
                    }
                    let mut verb = [0u16; 64];
                    if cm.GetCommandString(id as usize - 1, GCS_VERBW, None, PSTR(verb.as_mut_ptr() as *mut u8), verb.len() as u32).is_ok() {
                        let len = verb.iter().position(|&c| c == 0).unwrap_or(0);
                        verbs.push((String::from_utf16_lossy(&verb[..len]), id));
                    }
                }
            }
            let new_folder = verbs.iter().find(|(v, _)| v.eq_ignore_ascii_case("NewFolder")).map(|&(_, id)| id);
            let Some(id) = new_folder else {
                let _ = DestroyMenu(menu);
                panic!("no New > Folder in the background menu: {verbs:?}");
            };
            // The item is created before InvokeCommand returns, so the panel
            // can be re-read right away to rename it.
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: PCSTR((id - 1) as usize as *const u8),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            cm.InvokeCommand(&info).unwrap();
            let _ = DestroyMenu(menu);
            let made: Vec<PathBuf> = std::fs::read_dir(dir.path()).unwrap().flatten().map(|e| e.path()).collect();
            assert!(made.len() == 1 && made[0].is_dir(), "{made:?}");
        }
    }

    #[test]
    fn panel_cache_keeps_thumbnail_colors_and_alpha() {
        use windows::Win32::Graphics::Gdi::CreateBitmap;
        for (bgra, expected) in [
            ([11u8, 24, 53, 0], [53, 24, 11, 255]),
            ([11, 24, 53, 255], [53, 24, 11, 255]),
            // Preserve integer division in the original unpremultiplication.
            ([0, 32, 64, 128], [127, 63, 0, 128]),
        ] {
            let bitmap = unsafe { CreateBitmap(1, 1, 1, 32, Some(bgra.as_ptr().cast())) };
            assert_eq!(super::take_thumbnail(bitmap).unwrap().rgba, expected);
        }
    }
}
