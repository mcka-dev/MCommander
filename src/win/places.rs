//! Panel destinations and virtual folders owned by Windows Explorer.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::Arc;

use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, HWND};
use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay};
use windows::Win32::Storage::EnhancedStorage::{PKEY_DateModified, PKEY_FileName, PKEY_Size};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_HIDDEN, SFGAO_STREAM};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile,
    FOLDERID_Videos, IEnumShellItems, IShellItem, IShellItem2, KF_FLAG_DONT_VERIFY, SHCreateItemFromParsingName, SHGetKnownFolderPath,
    IContextMenu, ILFindLastID, ILGetSize, IShellFolder, SHBindToParent, SHGetIDListFromObject, SHParseDisplayName,
    SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::TPM_TOPALIGN;
use windows::core::{GUID, Interface, Owned, PCWSTR, PWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Folder(GUID),
    Shell(&'static str),
    Network,
}

pub const PROFILE: Place = Place::Folder(FOLDERID_Profile);
pub const DESKTOP: Place = Place::Folder(FOLDERID_Desktop);
pub const THIS_PC: Place = Place::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}");
pub const CONTROL_PANEL: Place = Place::Shell("::{26EE0668-A00A-44D7-9371-BEB064C98683}");
pub const FONTS: Place = Place::Shell("shell:Fonts");
pub const PRINTERS: Place = Place::Shell("shell:PrintersFolder");

const GALLERY: &str = "::{E88865EA-0E1C-4E20-9AA6-EDCD0212C87C}";
pub const LINUX: &str = "::{B2B4A4D1-2754-4140-A2EB-9A76D9D7CDC6}";
pub const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
pub(crate) const LOCAL_NETWORK: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";
const PLACES: [(&str, Place); 15] = [
    // The Quick Access namespace also resolves to Home on Windows 11.
    ("Home", Place::Shell("shell:::{679F85CB-0220-4080-B29B-5540CC05AAB6}")),
    ("Gallery", Place::Shell(GALLERY)),
    ("Desktop", DESKTOP),
    ("Documents", Place::Folder(FOLDERID_Documents)),
    ("Downloads", Place::Folder(FOLDERID_Downloads)),
    ("Music", Place::Folder(FOLDERID_Music)),
    ("Pictures", Place::Folder(FOLDERID_Pictures)),
    ("Videos", Place::Folder(FOLDERID_Videos)),
    ("User profile", PROFILE),
    ("This PC", THIS_PC),
    ("Libraries", Place::Shell("::{031E4825-7B94-4DC3-B131-E946B44C8DD5}")),
    ("Network", Place::Network),
    ("Linux", Place::Shell(LINUX)),
    ("Control Panel", CONTROL_PANEL),
    ("Recycle Bin", Place::Shell(RECYCLE_BIN)),
];

pub fn entries() -> impl Iterator<Item = (&'static str, Place)> {
    // Gallery is absent on Windows 10 and earlier Windows 11 builds.
    static HAS_GALLERY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    PLACES.into_iter().filter(|&(_, place)| match place {
        Place::Shell(LINUX) => !wsl_distributions().is_empty(),
        Place::Shell(GALLERY) => *HAS_GALLERY.get_or_init(|| unsafe {
            let mut id = std::ptr::null_mut();
            let result = SHParseDisplayName(super::pcwstr(&super::wide(GALLERY)), None, &mut id, 0, None);
            CoTaskMemFree(Some(id.cast()));
            result.is_ok()
        }),
        _ => true,
    })
}

/// WSL registrations are per Windows user. No distribution is started to list them.
pub fn wsl_distributions() -> Vec<String> {
    let mut key = HKEY::default();
    let path = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Lxss");
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path, None, KEY_READ, &mut key) } != ERROR_SUCCESS {
        return Vec::new();
    }
    let key = unsafe { Owned::new(key) };
    let mut distributions = Vec::new();
    let mut subkey = [0u16; 256];
    for index in 0.. {
        let mut len = subkey.len() as u32;
        match unsafe { RegEnumKeyExW(*key, index, Some(PWSTR(subkey.as_mut_ptr())), &mut len, None, None, None, None) } {
            ERROR_SUCCESS => {}
            ERROR_MORE_DATA => continue,
            _ => break,
        }
        let subkey = PCWSTR(subkey.as_ptr());
        if let Some(name) = registry_text(*key, subkey, w!("DistributionName"))
            && !matches!(name.as_str(), "" | "." | "..")
            && !name.contains(['\\', '/', ':', '\0'])
        {
            distributions.push(name);
        }
    }
    distributions
}

pub(crate) fn registry_text(key: HKEY, subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut bytes = std::mem::size_of_val(&buffer) as u32;
    let status = unsafe {
        RegGetValueW(key, subkey, value, RRF_RT_REG_SZ, None, Some(buffer.as_mut_ptr().cast()), Some(&mut bytes))
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let end = buffer.iter().position(|&char| char == 0)?;
    String::from_utf16(&buffer[..end]).ok()
}

pub fn wsl_host() -> &'static str {
    // Explorer advertises the modern alias on Windows that support it.
    let key = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\IdListAliasTranslations\\WSL");
    match registry_text(HKEY_LOCAL_MACHINE, key, w!("Source")).as_deref() {
        Some(source) if source.eq_ignore_ascii_case(r"\\wsl.localhost") => "wsl.localhost",
        _ => "wsl$",
    }
}

pub fn folder_path(id: &GUID) -> Result<PathBuf, String> {
    // Resolve redirected folders on selection. Let panel navigation report access errors.
    unsafe {
        let path = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY, None).map_err(|e| e.message())?;
        let result = OsString::from_wide(path.as_wide());
        CoTaskMemFree(Some(path.0.cast()));
        Ok(PathBuf::from(result))
    }
}

pub(crate) fn folder_variable(name: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, FOLDERID_ProgramData, FOLDERID_PublicDesktop,
        FOLDERID_PublicDocuments, FOLDERID_PublicPictures, FOLDERID_RoamingAppData};
    let standard = match name {
        "APPDATA" | "RoamingAppData" => Some(FOLDERID_RoamingAppData),
        "PERSONAL" | "Personal" | "Documents" => Some(FOLDERID_Documents),
        "LOCAL_APPDATA" | "LocalAppData" => Some(FOLDERID_LocalAppData),
        "COMMON_APPDATA" | "ProgramData" => Some(FOLDERID_ProgramData),
        "COMMON_DESKTOPDIRECTORY" | "PublicDesktop" => Some(FOLDERID_PublicDesktop),
        "COMMON_DOCUMENTS" | "PublicDocuments" => Some(FOLDERID_PublicDocuments),
        "COMMON_PICTURES" | "PublicPictures" => Some(FOLDERID_PublicPictures),
        "DESKTOP" | "Desktop" => Some(FOLDERID_Desktop),
        "Downloads" => Some(FOLDERID_Downloads),
        "MYPICTURES" | "Pictures" => Some(FOLDERID_Pictures),
        "MYVIDEO" | "Videos" => Some(FOLDERID_Videos),
        "MYMUSIC" | "Music" => Some(FOLDERID_Music),
        "Profile" => Some(FOLDERID_Profile),
        _ => None,
    };
    let id = if let Some(guid) = name.strip_prefix('{').and_then(|value| value.strip_suffix('}')) {
        GUID::try_from(guid).ok()?
    } else if let Some(id) = standard {
        id
    } else {
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::{IKnownFolderManager, KnownFolderManager};
        let name = match name {
            "COMMON_PROGRAMS" => "CommonPrograms",
            "COMMON_STARTMENU" => "CommonStartMenu",
            "COMMON_STARTUP" => "CommonStartup",
            name => name,
        };
        let name = super::wide(name);
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
            let result = (|| {
                let manager: IKnownFolderManager = CoCreateInstance(&KnownFolderManager, None, CLSCTX_INPROC_SERVER)?;
                manager.GetFolderByName(super::pcwstr(&name))?.GetId()
            })();
            CoUninitialize();
            result.ok()?
        }
    };
    folder_path(&id).ok().map(|path| path.to_string_lossy().into_owned())
}

pub fn display_name() -> Option<String> {
    let mut buffer = [0u16; 512];
    let mut len = buffer.len() as u32;
    let ok = unsafe { GetUserNameExW(NameDisplay, Some(PWSTR(buffer.as_mut_ptr())), &mut len) };
    (ok && len > 0).then(|| String::from_utf16_lossy(&buffer[..len as usize]))
}

fn shell_folder(name: &str) -> windows::core::Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(super::pcwstr(&super::wide(name)), None) }
}

/// Resolves an icon on the COM-initialized Shell icon loader.
pub(crate) fn icon(place: Place) -> Option<super::IconImage> {
    use windows::Win32::UI::Shell::{FOLDERID_NetworkFolder, SHGetKnownFolderItem};

    let item: IShellItem = match place {
        Place::Folder(id) => unsafe { SHGetKnownFolderItem(&id, KF_FLAG_DONT_VERIFY, None) },
        Place::Network => unsafe { SHGetKnownFolderItem(&FOLDERID_NetworkFolder, KF_FLAG_DONT_VERIFY, None) },
        Place::Shell(name) => shell_folder(name),
    }.ok()?;
    ShellId::from_item(&item).ok()?.icon(true)
}

pub fn title(place: Place) -> &'static str {
    PLACES.iter().find(|(_, p)| *p == place).map_or("Windows", |(label, _)| label)
}

fn item_name(item: &IShellItem, kind: SIGDN) -> Option<OsString> {
    unsafe {
        let name = item.GetDisplayName(kind).ok()?;
        let text = OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0.cast()));
        (!text.is_empty()).then_some(text)
    }
}

/// An owned absolute PIDL, copied from the Shell before the listing apartment exits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShellId(Arc<[u8]>);

impl ShellId {
    pub(super) fn from_item(item: &IShellItem) -> windows::core::Result<Self> {
        unsafe {
            let id = SHGetIDListFromObject(item)?;
            let bytes = std::slice::from_raw_parts(id.cast::<u8>(), ILGetSize(Some(id)) as usize);
            let owned = Self(Arc::from(bytes));
            CoTaskMemFree(Some(id.cast()));
            Ok(owned)
        }
    }

    fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0.as_ptr().cast()
    }

    /// Reads the item's own icon on the COM-initialized icon loader.
    pub(crate) fn icon(&self, large: bool) -> Option<super::IconImage> {
        use windows::Win32::UI::Shell::{SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON};
        let size = if large { SHGFI_LARGEICON } else { SHGFI_SMALLICON };
        unsafe {
            super::icon_from_shell_info(PCWSTR(self.as_ptr().cast()), Default::default(), SHGFI_ICON | SHGFI_PIDL | size)
        }
    }

    // A child PIDL is only meaningful relative to its own parent folder.
    fn parent_bytes(&self) -> &[u8] {
        let child_size = unsafe { ILGetSize(Some(ILFindLastID(self.as_ptr()))) } as usize;
        &self.0[..self.0.len() - child_size]
    }

    pub fn open(&self, hwnd: HWND) -> Result<(), String> {
        use windows::Win32::UI::Shell::{SEE_MASK_IDLIST, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_IDLIST | SEE_MASK_NOASYNC,
            hwnd,
            lpIDList: self.as_ptr().cast_mut().cast(),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        unsafe { ShellExecuteExW(&mut info) }.map_err(|e| e.message())
    }
}

fn item_menu(hwnd: HWND, ids: &[&ShellId]) -> windows::core::Result<IContextMenu> {
    let first = ids.first().ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_INVALIDARG))?;
    if ids.iter().skip(1).any(|id| id.parent_bytes() != first.parent_bytes()) {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
    }
    unsafe {
        let parent: IShellFolder = SHBindToParent(first.as_ptr(), None)?;
        let children: Vec<_> = ids.iter().map(|id| ILFindLastID(id.as_ptr()).cast_const()).collect();
        parent.GetUIObjectOf(hwnd, &children, None)
    }
}

pub fn context_menu(hwnd: HWND, ids: &[&ShellId], point: (i32, i32), extended: bool, open_in_panel: bool) -> Result<Option<super::MenuOutcome>, String> {
    let Ok(menu) = item_menu(hwnd, ids) else { return Ok(None) };
    unsafe { super::track_shell_menu(hwnd, &menu, Some(point), super::shell_menu_flags(extended), TPM_TOPALIGN, open_in_panel, super::MenuSupplement::None) }
        .map(Some).map_err(|e| e.message())
}

pub struct Item {
    pub label: String,
    pub directory: bool,
    pub path: Option<PathBuf>,
    pub parsing_name: Option<String>,
    pub id: Option<ShellId>,
    pub original_path: Option<PathBuf>,
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
}

/// Enumerate on the listing thread. No COM interfaces cross the apartment boundary.
pub fn enumerate(name: &str, show_hidden: bool, mut emit: impl FnMut(Item)) -> Result<(), String> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(|e| e.message())?;
        let result = (|| -> windows::core::Result<()> {
            let folder = shell_folder(name)?;
            let children: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut next = [None];
                children.Next(&mut next, None)?;
                let [Some(child)] = next else { break };
                let attrs = child.GetAttributes(SFGAO_FOLDER | SFGAO_HIDDEN | SFGAO_STREAM).unwrap_or_default();
                if !show_hidden && attrs.contains(SFGAO_HIDDEN) {
                    continue;
                }
                let Some(mut label) = item_name(&child, SIGDN_NORMALDISPLAY) else { continue };
                // Never expose the backing $R file or the original path as an operation target.
                let path = if name == RECYCLE_BIN { None } else {
                    item_name(&child, SIGDN_FILESYSPATH).map(PathBuf::from).filter(|p| p.is_absolute())
                };
                let directory = attrs.contains(SFGAO_FOLDER) && (!attrs.contains(SFGAO_STREAM) || path.is_none());
                let parsing_name = if directory && path.is_none() && name != RECYCLE_BIN {
                    item_name(&child, SIGDN_DESKTOPABSOLUTEPARSING).and_then(|s| s.into_string().ok())
                } else {
                    None
                };
                let mut original_path = None;
                let mut size = 0;
                let mut modified = None;
                if name == RECYCLE_BIN && let Ok(properties) = child.cast::<IShellItem2>() {
                    // SIGDN_NORMALDISPLAY may include the original directory and omit the extension.
                    if let Ok(filename) = properties.GetString(&PKEY_FileName) {
                        let filename_text = OsString::from_wide(filename.as_wide());
                        let original = std::path::Path::new(&label);
                        if original.is_absolute() {
                            original_path = Some(original.with_file_name(&filename_text));
                        }
                        label = filename_text;
                        CoTaskMemFree(Some(filename.0.cast()));
                    }
                    size = properties.GetUInt64(&PKEY_Size).unwrap_or_default();
                    modified = properties.GetFileTime(&PKEY_DateModified).ok().and_then(|t| {
                        super::time_from_ticks((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime))
                    });
                }
                let id = ShellId::from_item(&child).ok();
                emit(Item { label: label.to_string_lossy().into_owned(), directory, path, parsing_name, id, original_path, size, modified });
            }
            Ok(())
        })();
        CoUninitialize();
        result.map_err(|e| e.message())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Shell::GCS_VERBW;
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, GetMenuItemCount, GetMenuItemID};
    use windows::core::{Owned, PSTR};

    #[test]
    fn shell_locations_supply_distinct_native_icons() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let computer = icon(Place::Shell("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
        let recycle_bin = icon(Place::Shell(RECYCLE_BIN));
        let documents = icon(Place::Folder(FOLDERID_Documents));
        let network = icon(Place::Network);
        unsafe { CoUninitialize() };

        let computer = computer.expect("This PC icon");
        let recycle_bin = recycle_bin.expect("Recycle Bin icon");
        let documents = documents.expect("Documents icon");
        let network = network.expect("Network icon");
        for image in [&computer, &recycle_bin, &documents, &network] {
            assert!(image.rgba.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0));
        }
        assert_ne!(computer.rgba, recycle_bin.rgba);
        assert_ne!(documents.rgba, recycle_bin.rgba);
        assert_ne!(network.rgba, computer.rgba);
    }

    fn menu_commands(ids: &[&ShellId], restore_test_items: bool) -> Vec<String> {
        use windows::Win32::UI::Shell::CMINVOKECOMMANDINFO;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCSTR;
        unsafe {
            let cm = item_menu(HWND::default(), ids).unwrap();
            let menu = Owned::new(CreatePopupMenu().unwrap());
            cm.QueryContextMenu(*menu, 0, 1, 0x7FFF, crate::win::shell_menu_flags(false)).ok().unwrap();
            let mut commands = std::collections::HashMap::new();
            for index in 0..GetMenuItemCount(Some(*menu)) {
                let id = GetMenuItemID(*menu, index);
                let mut verb = [0u16; 64];
                if id != 0 && id != u32::MAX
                    && cm.GetCommandString(id as usize - 1, GCS_VERBW, None, PSTR(verb.as_mut_ptr().cast()), verb.len() as u32).is_ok()
                {
                    commands.insert(String::from_utf16_lossy(&verb).trim_end_matches('\0').to_ascii_lowercase(), id - 1);
                }
            }
            if restore_test_items {
                assert!(commands.contains_key("undelete") && commands.contains_key("delete"));
                cm.InvokeCommand(&CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    lpVerb: PCSTR(commands["undelete"] as usize as *const u8),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                }).unwrap();
            }
            commands.into_keys().collect()
        }
    }

    #[test]
    #[ignore = "Opens the Region applet in an English Windows session"]
    fn live_open_region() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let (_, Place::Shell(root)) = entries().find(|(label, _)| *label == "Control Panel").unwrap() else { unreachable!() };
        let mut clock = None;
        enumerate(root, false, |item| {
            if item.label == "Clock and Region" {
                clock = item.parsing_name;
            }
        }).unwrap();
        let mut region = None;
        enumerate(&clock.unwrap(), false, |item| {
            if item.label == "Region" && !item.directory && item.path.is_none() {
                region = item.id;
            }
        }).unwrap();
        let region = region.unwrap();
        assert!(menu_commands(&[&region], false).iter().any(|key| key == "open"));
        region.open(HWND::default()).unwrap();
        unsafe { CoUninitialize() };
    }

    #[test]
    #[ignore = "Checks Windows Shell menus in an interactive English Windows profile"]
    fn live_place_menus() {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let items = |name: &str| {
            let mut rows = Vec::new();
            enumerate(name, true, |item| rows.push(item)).unwrap();
            rows
        };
        let commands = |label: &str, item: &Item| {
            let verbs = menu_commands(&[item.id.as_ref().unwrap()], false);
            println!("{label} folder={} fs={} verbs={verbs:?}", item.directory, item.path.is_some());
            assert!(!verbs.is_empty());
        };
        for (label, place) in entries() {
            let Place::Shell(id) = place else { continue };
            let rows = items(id);
            if let Some(item) = rows.iter().find(|i| i.directory) {
                commands(label, item);
            }
            if let Some(item) = rows.iter().find(|i| !i.directory) {
                commands(label, item);
            }
            if label == "Control Panel" {
                let clock = rows.iter().find(|i| i.label == "Clock and Region").unwrap();
                for item in items(clock.parsing_name.as_ref().unwrap()) {
                    commands(&item.label, &item);
                }
            }
        }
        unsafe { CoUninitialize() };
    }

    #[test]
    #[ignore = "Interactive Windows test. Recycle and restore only the temporary ordinary siblings."]
    fn live_recycle_ordinary_siblings_before_hidden_prompt() {
        use crate::ops::{Change, Decision, Job, OpKind, OpRequest, Source};
        use std::{fs, time::{Duration, Instant}};
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("2026-12(1)");
        fs::create_dir(&folder).unwrap();
        let marker = format!("MCommander-{:?}", unsafe { windows::Win32::System::Com::CoCreateGuid().unwrap() });
        let ordinary = ["one", "two"].map(|s| folder.join(format!("{marker}-{s}.png")));
        let hidden = folder.join("hidden.png");
        fs::write(&hidden, b"protected").unwrap();
        unsafe { SetFileAttributesW(crate::win::pcwstr(&crate::win::wide_path(&hidden)), FILE_ATTRIBUTE_HIDDEN).unwrap() };
        for path in &ordinary { fs::write(path, b"plain").unwrap(); }
        let job = Job::start(1, OpRequest {
            kind: OpKind::Delete { recycle: true }, sources: vec![Source::Fs(folder.clone())],
            dest: None, mask: String::new(),
        }, egui::Context::default(), None);
        let start = Instant::now();
        let mut confirmed = false;
        let mut saw_hidden = false;
        loop {
            let p = job.progress();
            if p.finished {
                assert!(saw_hidden && p.errors.is_empty() && p.done_sources.is_empty() && p.transfer_skipped, "{p:?}");
                break;
            }
            if let Some((change @ Change::Delete { recycle: true, nonempty }, path)) = p.confirmation {
                if nonempty && !confirmed {
                    confirmed = true;
                    job.decide(Decision::ConfirmChange { change, path });
                } else if !nonempty && !saw_hidden {
                    saw_hidden = true;
                    assert_eq!(path, hidden.display().to_string());
                    assert!(ordinary.iter().all(|p| !p.exists()));
                    assert_eq!(p.files_done, 2);
                    job.decide(Decision::Skip);
                }
            }
            if start.elapsed() > Duration::from_secs(30) {
                job.cancel();
                panic!("Recycle job timed out");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs::read(&hidden).unwrap(), b"protected");
        let mut ids = Vec::new();
        enumerate(RECYCLE_BIN, true, |item| {
            if ordinary.iter().any(|p| p.file_name().unwrap() == item.label.as_str()) {
                ids.push(item.id.unwrap());
            }
        }).unwrap();
        assert_eq!(ids.len(), ordinary.len());
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        menu_commands(&ids.iter().collect::<Vec<_>>(), true);
        unsafe { CoUninitialize() };
        for path in ordinary { assert_eq!(fs::read(path).unwrap(), b"plain"); }
    }

    #[test]
    #[ignore = "Interactive Windows test. Recycle and restore only temporary test fixtures."]
    fn live_recycle_actions() {
        use crate::win::file_operation::Action;
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let marker = format!("MCommander-test-{:?}", unsafe { windows::Win32::System::Com::CoCreateGuid().unwrap() });
        println!("Test objects: {marker}");
        let list = || {
            let marker = marker.clone();
            std::thread::spawn(move || {
                let mut ids = Vec::new();
                let filename = format!("{marker}.txt");
                enumerate(RECYCLE_BIN, true, |item| {
                    if item.label == marker || item.label == filename {
                        ids.push(item.id.unwrap());
                    }
                }).unwrap();
                ids
            }).join().unwrap()
        };
        assert!(list().is_empty());
        let recycle_pair = |dir: &str| {
            let root = temp.path().join(dir);
            let file = root.join(format!("{marker}.txt"));
            let folder = root.join(&marker);
            fs::create_dir_all(folder.join("nested")).unwrap();
            fs::write(&file, dir).unwrap();
            fs::write(folder.join("nested/data.txt"), dir).unwrap();
            for path in [&file, &folder] {
                Action::Delete(path, true).perform(0, false).unwrap();
                assert!(!path.exists());
            }
            (file, folder)
        };
        let (file, folder) = recycle_pair("first");
        let first = list();
        assert_eq!(first.len(), 2);
        let (other_file, other_folder) = recycle_pair("second");
        let all = list();
        assert_eq!(all.len(), 4);
        assert!(first.iter().all(|id| all.contains(id)));
        let other: Vec<_> = all.iter().filter(|id| !first.contains(id)).collect();
        assert_eq!(other.len(), 2);
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        menu_commands(&first.iter().collect::<Vec<_>>(), true);
        assert_eq!(fs::read(&file).unwrap(), b"first");
        assert_eq!(fs::read(folder.join("nested/data.txt")).unwrap(), b"first");
        let remaining = list();
        assert_eq!(remaining.len(), 2);
        assert!(other.iter().all(|id| remaining.contains(id)));
        assert!(!other_file.exists() && !other_folder.exists());
        menu_commands(&other, true);
        assert!(list().is_empty());
        assert_eq!(fs::read(other_file).unwrap(), b"second");
        assert_eq!(fs::read(other_folder.join("nested/data.txt")).unwrap(), b"second");
        unsafe { CoUninitialize() };
    }
}
