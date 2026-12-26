//! Unicode WCX host based on the public Total Commander packer SDK.
use super::{Kind, Module, Plugin};
use crate::archive::{AddItem, ArchiveItem, normalize_inner};
use std::cell::Cell;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{
    RwLock,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Packers {
    plugins: Vec<Plugin>,
    ini: PathBuf,
}

impl Packers {
    pub fn new(plugins: &[Plugin], config: &Path) -> Self {
        Self {
            plugins: plugins
                .iter()
                .filter(|plugin| {
                    plugin.enabled
                        && plugin.kind == Kind::Packer
                        && !plugin.archive_extension.trim().is_empty()
                })
                .cloned()
                .collect(),
            ini: config.with_file_name("wcx.ini"),
        }
    }

    fn find(&self, path: &Path) -> Option<&Plugin> {
        if crate::archive::is_archive_name(path.to_str()?) {
            return None;
        }
        let extension = path.extension()?.to_str()?;
        self.plugins.iter().find(|plugin| {
            plugin
                .archive_extension
                .trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(extension)
        })
    }

    pub fn handles(&self, path: &Path) -> bool {
        self.find(path).is_some()
    }

    pub fn open(&self, path: &Path, code_page: Option<u32>) -> io::Result<crate::archive::ArchiveIndex> {
        match self.find(path).or_else(|| self.detect(path)) {
            Some(plugin) => crate::archive::ArchiveIndex::open_wcx(path, plugin.clone(), self.ini.clone()),
            None => crate::archive::ArchiveIndex::for_unpack(path, code_page),
        }
    }

    pub fn test(&self, path: &Path) -> io::Result<usize> {
        match self.find(path).or_else(|| self.detect(path)) {
            Some(plugin) => test(plugin, &self.ini, path),
            None => crate::archive::test_archive(path),
        }
    }

    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        self.plugins.iter().filter_map(|plugin| {
            let extension = plugin.archive_extension.trim().trim_start_matches('.');
            (!extension.is_empty()
                && extension.bytes().all(|c| c.is_ascii_alphanumeric())
                && !crate::archive::is_archive_name(&format!("archive.{extension}")))
            .then_some(extension)
        })
    }

    pub fn can_enter(&self, path: &Path) -> bool {
        self.find(path).is_some_and(|p| caps(p, &self.ini) & 256 == 0)
    }

    pub fn searchable(&self, path: &Path) -> bool {
        self.find(path).is_none_or(|p| caps(p, &self.ini) & 128 != 0)
    }

    pub fn writable(&self, path: &Path) -> bool {
        self.find(path).is_some_and(|p| caps(p, &self.ini) & (2 | 8) != 0)
    }

    fn detect(&self, path: &Path) -> Option<&Plugin> {
        if crate::archive::is_archive_name(&path.to_string_lossy()) {
            return None;
        }
        let _call = CALLS.write().unwrap();
        self.plugins.iter().find(|p| {
            let Ok(module) = load(p, &self.ini) else {
                return false;
            };
            if flags(&module, b"GetPackerCaps\0") & 64 == 0 {
                return false;
            }
            let Some(f) = module.symbol(b"CanYouHandleThisFileW\0") else {
                return false;
            };
            let get: unsafe extern "system" fn(*mut u16) -> i32 = unsafe { std::mem::transmute(f) };
            unsafe { get(crate::win::wide_path(path).as_mut_ptr()) != 0 }
        })
    }

    #[cfg(test)]
    pub fn create(
        &self,
        path: &Path,
        _sources: &[PathBuf],
        entries: &[AddItem],
        cancel: &AtomicBool,
    ) -> io::Result<()> {
        self.update(path, entries, None, None, false, cancel)
    }
}

fn flags(module: &Module, name: &'static [u8]) -> i32 {
    module.symbol(name).map_or(0, |f| {
        let get: unsafe extern "system" fn() -> i32 = unsafe { std::mem::transmute(f) };
        unsafe { get() }
    })
}

fn load(plugin: &Plugin, ini: &Path) -> io::Result<Module> {
    // Background flags cover archive operations, not concurrent initialization.
    static INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _init = INIT.lock().unwrap();
    let module = plugin.load()?;
    module.set_defaults(b"PackSetDefaultParams\0", ini, 21);
    super::credentials::register(&module, &plugin.path, ini, true);
    Ok(module)
}

fn caps(plugin: &Plugin, ini: &Path) -> i32 {
    let _call = CALLS.write().unwrap();
    load(plugin, ini).map_or(0, |m| flags(&m, b"GetPackerCaps\0"))
}

pub(super) fn configure(plugin: &Plugin, config: &Path) -> io::Result<()> {
    let _call = CALLS
        .try_write()
        .map_err(|_| io::Error::other("The packer is busy."))?;
    let m = load(plugin, &config.with_file_name("wcx.ini"))?;
    if flags(&m, b"GetPackerCaps\0") & 16 == 0 {
        return Err(io::Error::other("This packer has no settings dialog."));
    }
    let configure: unsafe extern "system" fn(Handle, Handle) =
        unsafe { std::mem::transmute(m.symbol(b"ConfigurePacker\0").ok_or(io::ErrorKind::Unsupported)?) };
    unsafe {
        configure(
            windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow().0,
            m.0.0,
        )
    };
    Ok(())
}

mod write;

type Handle = *mut c_void;
type Open = unsafe extern "system" fn(*mut OpenData) -> Handle;
type ReadHeader = unsafe extern "system" fn(Handle, *mut Header) -> i32;
type Process = unsafe extern "system" fn(Handle, i32, *mut u16, *mut u16) -> i32;
type Close = unsafe extern "system" fn(Handle) -> i32;
type SetCallback = unsafe extern "system" fn(Handle, extern "system" fn(*mut u16, i32) -> i32);

#[repr(C)]
struct OpenData {
    name: *mut u16,
    mode: i32,
    result: i32,
    comment: *mut u16,
    comment_len: i32,
    comment_size: i32,
    comment_state: i32,
}

#[repr(C)]
struct Header {
    archive: [u16; 1024],
    name: [u16; 1024],
    flags: i32,
    packed: u32,
    packed_high: u32,
    unpacked: u32,
    unpacked_high: u32,
    host_os: i32,
    crc: i32,
    time: u32,
    version: i32,
    method: i32,
    attributes: u32,
    comment: *mut u8,
    comment_len: i32,
    comment_size: i32,
    comment_state: i32,
    reserved: [u8; 1024],
}

const END_OF_ARCHIVE: i32 = 10;
const SKIP: i32 = 0;
const TEST: i32 = 1;
const EXTRACT: i32 = 2;
static CALLS: RwLock<()> = RwLock::new(());

type Guard = (
    Option<std::sync::RwLockReadGuard<'static, ()>>,
    Option<std::sync::RwLockWriteGuard<'static, ()>>,
);

fn guard(module: &Module, operation: i32, shared: std::sync::RwLockReadGuard<'static, ()>) -> Guard {
    if flags(module, b"GetBackgroundFlags\0") & operation != 0 {
        (Some(shared), None)
    } else {
        drop(shared);
        (None, Some(CALLS.write().unwrap()))
    }
}

fn reader(plugin: &Plugin, ini: &Path) -> io::Result<(Module, Guard)> {
    let shared = CALLS.read().unwrap();
    let module = load(plugin, ini)?;
    let call = guard(&module, 1, shared);
    Ok((module, call))
}

thread_local! {
    static CANCEL: Cell<*const AtomicBool> = const { Cell::new(std::ptr::null()) };
}

extern "system" fn progress(_: *mut u16, _: i32) -> i32 {
    i32::from(
        !CANCEL.with(|flag| unsafe { flag.get().as_ref() }.is_some_and(|flag| flag.load(Ordering::Relaxed))),
    )
}

extern "system" fn change_volume(name: *mut u16, mode: i32) -> i32 {
    if progress(name, 0) == 0 {
        return 0;
    }
    if mode != 0 || name.is_null() {
        return i32::from(mode == 1);
    }
    let Some(len) = (0..260).find(|i| unsafe { *name.add(*i) == 0 }) else {
        return 0;
    };
    let old = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(name, len) });
    let Ok(Some(path)) = crate::win::file_dialog::pick(Path::new(&old), false) else {
        return 0;
    };
    let path = crate::win::wide_path(&path);
    if path.len() > 260 {
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(path.as_ptr(), name, path.len()) };
    1
}

struct Session {
    handle: Handle,
    read: ReadHeader,
    process: Process,
    close: Close,
    _module: Module,
}

fn result(code: i32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        21 => Err(io::ErrorKind::Interrupted.into()),
        _ => Err(io::Error::other(format!("WCX returned error {code}."))),
    }
}

impl Session {
    fn open(module: Module, path: &Path, mode: i32) -> io::Result<Self> {
        let required = |name| {
            module.symbol(name).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "Archive operations require a Unicode WCX plugin.",
                )
            })
        };
        let open: Open = unsafe { std::mem::transmute(required(b"OpenArchiveW\0")?) };
        let read: ReadHeader = unsafe { std::mem::transmute(required(b"ReadHeaderExW\0")?) };
        let process: Process = unsafe { std::mem::transmute(required(b"ProcessFileW\0")?) };
        let close: Close = unsafe { std::mem::transmute(required(b"CloseArchive\0")?) };

        let mut name = crate::win::wide_path(&std::path::absolute(path)?);
        let mut data = OpenData {
            name: name.as_mut_ptr(),
            mode,
            result: 0,
            comment: std::ptr::null_mut(),
            comment_len: 0,
            comment_size: 0,
            comment_state: 0,
        };
        let handle = unsafe { open(&mut data) };
        if handle.is_null() || handle as isize == -1 {
            result(data.result)?;
            return Err(io::Error::other("The WCX plugin could not open the archive."));
        }
        let session = Self {
            handle,
            read,
            process,
            close,
            _module: module,
        };
        result(data.result)?;
        for (export, callback) in [
            (
                b"SetProcessDataProcW\0".as_slice(),
                progress as extern "system" fn(_, _) -> _,
            ),
            (b"SetChangeVolProcW\0".as_slice(), change_volume),
        ] {
            if let Some(symbol) = session._module.symbol(export) {
                let set: SetCallback = unsafe { std::mem::transmute(symbol) };
                unsafe { set(handle, callback) };
            }
        }
        Ok(session)
    }

    fn next(&self, index: usize) -> io::Result<Option<ArchiveItem>> {
        // The WCX C structure contains only integers, arrays and a nullable pointer.
        let mut header: Header = unsafe { std::mem::zeroed() };
        let code = unsafe { (self.read)(self.handle, &mut header) };
        if code == END_OF_ARCHIVE {
            return Ok(None);
        }
        result(code)?;
        let end = header
            .name
            .iter()
            .position(|&word| word == 0)
            .ok_or(io::ErrorKind::InvalidData)?;
        let name = String::from_utf16(&header.name[..end]).map_err(io::Error::other)?;
        let path = normalize_inner(&name)
            .filter(|path| !name.starts_with(['/', '\\']) && path.split('/').all(crate::vfs::valid_file_name))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Unsafe WCX member name."))?;
        let is_dir = header.attributes & crate::format::ATTR_DIRECTORY != 0;
        Ok(Some(ArchiveItem {
            path,
            index,
            is_dir,
            size: if is_dir {
                0
            } else {
                u64::from(header.unpacked_high) << 32 | u64::from(header.unpacked)
            },
            modified: crate::archive::dos_time(header.time),
        }))
    }

    fn process(&self, operation: i32, target: Option<&Path>, cancel: &AtomicBool) -> io::Result<()> {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut name = target.map(crate::win::wide_path);
        let previous = CANCEL.replace(cancel as *const _);
        let code = unsafe {
            (self.process)(
                self.handle,
                operation,
                std::ptr::null_mut(),
                name.as_mut().map_or(std::ptr::null_mut(), Vec::as_mut_ptr),
            )
        };
        CANCEL.set(previous);
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        result(code)
    }

    fn finish(mut self, cancel: &AtomicBool) -> io::Result<()> {
        let handle = std::mem::replace(&mut self.handle, std::ptr::null_mut());
        let previous = CANCEL.replace(cancel as *const _);
        let code = unsafe { (self.close)(handle) };
        CANCEL.set(previous);
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        result(code)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.close)(self.handle) };
        }
    }
}

pub(crate) fn list(plugin: &Plugin, ini: &Path, path: &Path) -> io::Result<Vec<ArchiveItem>> {
    let (module, _call) = reader(plugin, ini)?;
    let session = Session::open(module, path, 0)?;
    let cancel = AtomicBool::new(false);
    let mut items = Vec::new();
    for index in 0..1_000_000 {
        let Some(item) = session.next(index)? else {
            session.finish(&cancel)?;
            return Ok(items);
        };
        session.process(SKIP, None, &cancel)?;
        items.push(item);
    }
    Err(io::Error::other("Too many WCX archive members."))
}

pub(crate) fn read(
    plugin: &Plugin,
    ini: &Path,
    path: &Path,
    items: &[ArchiveItem],
    wanted: &dyn Fn(&str) -> bool,
    consume: &mut dyn FnMut(&ArchiveItem, &mut dyn Read) -> io::Result<bool>,
    cancel: &AtomicBool,
) -> io::Result<()> {
    let (module, _call) = reader(plugin, ini)?;
    let session = Session::open(module, path, 1)?;
    let stage = tempfile::tempdir()?;
    let mut deferred = Vec::new();
    let mut finished_early = false;
    for expected in items {
        let item = session
            .next(expected.index)?
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        if item.path != expected.path || item.is_dir != expected.is_dir || item.size != expected.size {
            return Err(io::Error::other("The WCX archive changed since it was listed."));
        }
        if item.is_dir || !wanted(&item.path) {
            session.process(SKIP, None, cancel)?;
            continue;
        }
        let output = stage.path().join(item.index.to_string());
        session.process(EXTRACT, Some(&output), cancel)?;
        // Some packers create the requested outputs in CloseArchive.
        if !output.try_exists()? || !deferred.is_empty() {
            deferred.push((expected, output));
        } else if !consume_extracted(expected, &output, consume, cancel)? {
            finished_early = true;
            break;
        }
    }
    if !finished_early && session.next(items.len())?.is_some() {
        return Err(io::Error::other("The WCX archive changed since it was listed."));
    }
    session.finish(cancel)?;
    for (item, path) in deferred {
        if !consume_extracted(item, &path, consume, cancel)? {
            break;
        }
    }
    Ok(())
}

fn consume_extracted(
    item: &ArchiveItem,
    path: &Path,
    consume: &mut dyn FnMut(&ArchiveItem, &mut dyn Read) -> io::Result<bool>,
    cancel: &AtomicBool,
) -> io::Result<bool> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file() || crate::safe_output::is_reparse(&metadata) || metadata.len() != item.size {
        return Err(io::Error::other(
            "The WCX plugin returned an invalid extracted file.",
        ));
    }
    let next = consume(item, &mut File::open(path)?)?;
    std::fs::remove_file(path)?;
    Ok(next)
}

fn test(plugin: &Plugin, ini: &Path, path: &Path) -> io::Result<usize> {
    test_with_cancel(plugin, ini, path, &AtomicBool::new(false))
}

fn test_with_cancel(plugin: &Plugin, ini: &Path, path: &Path, cancel: &AtomicBool) -> io::Result<usize> {
    let (module, _call) = reader(plugin, ini)?;
    let session = Session::open(module, path, 1)?;
    let mut files = 0;
    for index in 0..1_000_000 {
        let Some(item) = session.next(index)? else {
            session.finish(cancel)?;
            return Ok(files);
        };
        session.process(if item.is_dir { SKIP } else { TEST }, None, cancel)?;
        files += usize::from(!item.is_dir);
    }
    Err(io::Error::other("Too many WCX archive members."))
}
