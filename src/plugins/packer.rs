//! Unicode WCX host based on the public Total Commander packer SDK.
use super::{Kind, Module, Plugin};
use crate::archive::{AddItem, ArchiveItem, normalize_inner};
use std::cell::Cell;
use std::collections::BTreeMap;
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
    external_reader: Option<PathBuf>,
    name_encodings: BTreeMap<PathBuf, u32>,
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
            external_reader: None,
            name_encodings: BTreeMap::new(),
        }
    }

    pub fn with_external_reader(mut self, reader: Option<PathBuf>) -> Self {
        self.external_reader = reader;
        self
    }

    pub(crate) fn keep_name_encodings(&mut self, previous: &Self) {
        self.name_encodings.clone_from(&previous.name_encodings);
    }

    pub(crate) fn name_encoding(&self, path: &Path) -> Option<u32> {
        self.name_encodings.get(path).copied()
    }

    pub(crate) fn set_name_encoding(&mut self, path: &Path, code_page: Option<u32>) {
        if let Some(code_page) = code_page { self.name_encodings.insert(path.to_owned(), code_page); }
        else { self.name_encodings.remove(path); }
    }

    pub(crate) fn require_standard_names(&self, path: &Path) -> io::Result<()> {
        if self.name_encoding(path).is_some() {
            return Err(io::Error::other("Set archive name encoding to Automatic before editing the archive."));
        }
        Ok(())
    }
    fn find(&self, path: &Path) -> Option<&Plugin> {
        if crate::archive::is_archive_name(path.to_str()?) {
            return None;
        }
        self.registered(path)
    }

    fn registered(&self, path: &Path) -> Option<&Plugin> {
        let extension = path.extension()?.to_str()?;
        self.plugins.iter().find(|plugin| {
            plugin
                .archive_extensions()
                .any(|ext| ext.eq_ignore_ascii_case(extension))
        })
    }

    pub fn handles(&self, path: &Path) -> bool {
        self.find(path).is_some()
    }

    pub fn has_registered_packer(&self, path: &Path) -> bool {
        self.registered(path).is_some()
    }

    fn configured_reader(&self, path: &Path) -> Option<&Plugin> {
        self.find(path).or_else(|| {
            let (base, 1) = volume::numbered(path)? else {
                return None;
            };
            let extension = Path::new(base).extension()?.to_str()?;
            self.plugins.iter().find(|plugin| {
                plugin.archive_extensions().any(|ext| {
                    ext.eq_ignore_ascii_case(extension)
                        || ext
                            .rsplit_once('_')
                            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case(extension))
                })
            })
        })
    }

    pub fn open(
        &self,
        path: &Path,
        code_page: Option<u32>,
    ) -> io::Result<crate::archive::ArchiveIndex> {
        self.open_cancellable(path, code_page, &AtomicBool::new(false))
    }

    pub fn open_cancellable(
        &self,
        path: &Path,
        code_page: Option<u32>,
        cancel: &AtomicBool,
    ) -> io::Result<crate::archive::ArchiveIndex> {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match self.configured_reader(path).or_else(|| self.detect(path)) {
            Some(plugin) => crate::archive::ArchiveIndex::open_wcx(
                path,
                plugin.clone(),
                self.ini.clone(),
                cancel,
            ),
            None => crate::archive::ArchiveIndex::for_unpack(path, code_page.or_else(|| self.name_encoding(path)), self.external_reader.as_deref()),
        }
    }

    pub fn test(&self, path: &Path) -> io::Result<usize> {
        match self.configured_reader(path).or_else(|| self.detect(path)) {
            Some(plugin) => test(plugin, &self.ini, path),
            None if self.external_reader.is_some() && matches!(crate::archive::format_of(&path.to_string_lossy()),
                Some(crate::archive::Format::Legacy(_) | crate::archive::Format::Windows(_))) => {
                let index = crate::archive::ArchiveIndex::for_unpack(path, None, self.external_reader.as_deref())?;
                crate::archive::verify(&index, &AtomicBool::new(false))
            }
            None => crate::archive::test_archive(path),
        }
    }

    pub fn extensions(&self) -> impl Iterator<Item = &str> {
        self.plugins
            .iter()
            .flat_map(Plugin::archive_extensions)
            .filter(|ext| !crate::archive::is_archive_name(&format!("archive.{ext}")))
    }

    pub fn can_enter(&self, path: &Path) -> bool {
        self.configured_reader(path)
            .is_some_and(|p| caps(p, &self.ini) & 256 == 0)
    }

    pub fn searchable(&self, path: &Path) -> bool {
        self.configured_reader(path)
            .is_none_or(|p| caps(p, &self.ini) & 128 != 0)
    }

    pub fn writable(&self, path: &Path) -> bool {
        volume::numbered(path).is_none()
            && self
                .find(path)
                .is_some_and(|p| caps(p, &self.ini) & (2 | 8) != 0)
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
    let configure: unsafe extern "system" fn(Handle, Handle) = unsafe {
        std::mem::transmute(
            m.symbol(b"ConfigurePacker\0")
                .ok_or(io::ErrorKind::Unsupported)?,
        )
    };
    unsafe {
        configure(
            windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow().0,
            m.0.0,
        )
    };
    Ok(())
}

#[cfg(test)]
mod tests;
mod volume;
mod media;
pub(crate) use media::VolumePrompt;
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

fn guard(
    module: &Module,
    operation: i32,
    shared: std::sync::RwLockReadGuard<'static, ()>,
) -> Guard {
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
    static ACTIVE: Cell<*const Call> = const { Cell::new(std::ptr::null()) };
    static STAGED: Cell<volume::Access> = const { Cell::new(volume::Access::External) };
    static CLEANUP: Cell<bool> = const { Cell::new(false) };
    #[cfg(test)]
    static PICK_VOLUME: Cell<Option<fn(&Path) -> Option<PathBuf>>> = const { Cell::new(None) };
}

struct Call {
    archive: PathBuf,
    cancel: *const AtomicBool,
    aborted: Cell<bool>,
    staged_volume_request: Cell<bool>,
}

fn scoped<T: Copy, R>(cell: &Cell<T>, value: T, run: impl FnOnce() -> R) -> R {
    struct Restore<'a, T: Copy>(&'a Cell<T>, T);
    impl<T: Copy> Drop for Restore<'_, T> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }
    let _reset = Restore(cell, cell.replace(value));
    run()
}

fn call<R>(
    archive: &Path,
    cancel: &AtomicBool,
    run: impl FnOnce() -> io::Result<R>,
) -> io::Result<R> {
    if cancel.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let call = Call {
        archive: std::path::absolute(archive)?,
        cancel,
        aborted: Cell::new(false),
        staged_volume_request: Cell::new(false),
    };
    let value = ACTIVE.with(|active| scoped(active, &call, run));
    if call.staged_volume_request.get() {
        Err(io::Error::other(
            "The WCX plugin needs another volume. The staged archive cannot be changed safely.",
        ))
    } else if call.aborted.get() || cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        value
    }
}

fn active_call<R>(run: impl FnOnce(Option<&Call>) -> R) -> R {
    // The pointer is installed only for synchronous calls on this thread.
    ACTIVE.with(|active| run(unsafe { active.get().as_ref() }))
}

extern "system" fn progress(_: *mut u16, _: i32) -> i32 {
    i32::from(
        !CLEANUP.get()
            && !active_call(|call| {
                call.is_some_and(|call| {
                    call.aborted.get()
                        || call.staged_volume_request.get()
                        || unsafe { (*call.cancel).load(Ordering::Relaxed) }
                })
            }),
    )
}

fn pick_volume(path: &Path) -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(pick) = PICK_VOLUME.get() {
        return pick(path);
    }
    crate::win::file_dialog::pick(path, false).ok().flatten()
}

extern "system" fn change_volume(name: *mut u16, mode: i32) -> i32 {
    if progress(name, 0) == 0 {
        return 0;
    }
    if mode == 1 {
        return 1;
    }
    if mode != 0 || name.is_null() {
        return 0;
    }
    active_call(|call| {
        let Some(call) = call else { return 0 };
        let access = STAGED.get();
        const CAPACITY: usize = 260;
        let resolve = || -> Option<Vec<u16>> {
            let len = (0..CAPACITY).find(|i| unsafe { *name.add(*i) == 0 })?;
            let old = String::from_utf16(unsafe { std::slice::from_raw_parts(name, len) }).ok()?;
            let hint = call.archive.parent()?;
            let path = match access {
                volume::Access::External => {
                    volume::answer(volume::Access::Check, &call.archive, Path::new(&old))
                        .or_else(|| pick_volume(&hint.join(old)))
                        .filter(|path| path.is_absolute() && path.is_file())?
                }
                volume::Access::Single => return None,
                _ => volume::answer(access, &call.archive, Path::new(&old))?,
            };
            if progress(name, 0) == 0 {
                return None;
            }
            let wide = crate::win::wide_path(&path);
            (wide.len() <= CAPACITY).then_some(wide)
        };
        let Some(path) = resolve() else {
            if access == volume::Access::External {
                call.aborted.set(true);
            } else {
                call.staged_volume_request.set(true);
            }
            return 0;
        };
        unsafe { std::ptr::copy_nonoverlapping(path.as_ptr(), name, path.len()) };
        1
    })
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
            return Err(io::Error::other(
                "The WCX plugin could not open the archive.",
            ));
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
        if progress(std::ptr::null_mut(), 0) == 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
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
            .filter(|path| {
                !name.starts_with(['/', '\\']) && path.split('/').all(crate::vfs::valid_file_name)
            })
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

    fn process(&self, operation: i32, target: Option<&Path>) -> io::Result<()> {
        if progress(std::ptr::null_mut(), 0) == 0 {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut name = target.map(crate::win::wide_path);
        let code = unsafe {
            (self.process)(
                self.handle,
                operation,
                std::ptr::null_mut(),
                name.as_mut().map_or(std::ptr::null_mut(), Vec::as_mut_ptr),
            )
        };
        result(code)
    }

    fn finish(mut self) -> io::Result<()> {
        let handle = std::mem::replace(&mut self.handle, std::ptr::null_mut());
        result(unsafe { (self.close)(handle) })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            CLEANUP.with(|cleanup| scoped(cleanup, true, || unsafe { (self.close)(self.handle) }));
        }
    }
}

pub(crate) fn list_with_cancel(
    plugin: &Plugin,
    ini: &Path,
    path: &Path,
    cancel: &AtomicBool,
) -> io::Result<Vec<ArchiveItem>> {
    call(path, cancel, || {
        let (module, _call) = reader(plugin, ini)?;
        let session = Session::open(module, path, 0)?;
        let mut items = Vec::new();
        for index in 0..1_000_000 {
            let Some(item) = session.next(index)? else {
                session.finish()?;
                return Ok(items);
            };
            session.process(SKIP, None)?;
            items.push(item);
        }
        Err(io::Error::other("Too many WCX archive members."))
    })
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
    call(path, cancel, || {
        let (module, _call) = reader(plugin, ini)?;
        let stage = tempfile::tempdir()?;
        let session = Session::open(module, path, 1)?;
        let mut deferred = Vec::new();
        let mut finished_early = false;
        for expected in items {
            let item = session
                .next(expected.index)?
                .ok_or(io::ErrorKind::UnexpectedEof)?;
            if item.path != expected.path
                || item.is_dir != expected.is_dir
                || item.size != expected.size
            {
                return Err(io::Error::other(
                    "The WCX archive changed since it was listed.",
                ));
            }
            if item.is_dir || !wanted(&item.path) {
                session.process(SKIP, None)?;
                continue;
            }
            let output = stage.path().join(item.index.to_string());
            session.process(EXTRACT, Some(&output))?;
            if progress(std::ptr::null_mut(), 0) == 0 {
                return Err(io::ErrorKind::Interrupted.into());
            }
            // Some packers create the requested outputs in CloseArchive.
            if !output.try_exists()? || !deferred.is_empty() {
                deferred.push((expected, output));
            } else if !consume_extracted(expected, &output, consume, cancel)? {
                finished_early = true;
                break;
            }
        }
        if !finished_early && session.next(items.len())?.is_some() {
            return Err(io::Error::other(
                "The WCX archive changed since it was listed.",
            ));
        }
        session.finish()?;
        for (item, path) in deferred {
            if !consume_extracted(item, &path, consume, cancel)? {
                break;
            }
        }
        Ok(())
    })
}

fn consume_extracted(
    item: &ArchiveItem,
    path: &Path,
    consume: &mut dyn FnMut(&ArchiveItem, &mut dyn Read) -> io::Result<bool>,
    cancel: &AtomicBool,
) -> io::Result<bool> {
    if cancel.load(Ordering::Relaxed) || progress(std::ptr::null_mut(), 0) == 0 {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let metadata = path.symlink_metadata()?;
    if !metadata.is_file()
        || crate::safe_output::is_reparse(&metadata)
        || metadata.len() != item.size
    {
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

fn test_with_cancel(
    plugin: &Plugin,
    ini: &Path,
    path: &Path,
    cancel: &AtomicBool,
) -> io::Result<usize> {
    call(path, cancel, || {
        let (module, _call) = reader(plugin, ini)?;
        let session = Session::open(module, path, 1)?;
        let mut files = 0;
        for index in 0..1_000_000 {
            let Some(item) = session.next(index)? else {
                session.finish()?;
                return Ok(files);
            };
            session.process(if item.is_dir { SKIP } else { TEST }, None)?;
            files += usize::from(!item.is_dir);
        }
        Err(io::Error::other("Too many WCX archive members."))
    })
}
