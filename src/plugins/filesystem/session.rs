use super::{Init, Plugin};
use crate::plugins::Module;
use crate::plugins::content::ansi_text;
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{FILETIME, HWND};

pub(crate) struct Request {
    pub kind: i32,
    pub title: String,
    pub message: String,
    pub text: String,
    pub limit: usize,
    pub reply: mpsc::SyncSender<Option<String>>,
}

pub(crate) type Prompt = Arc<dyn Fn(Request) + Send + Sync>;
type Job = Box<dyn FnOnce(io::Result<&Session>) + Send>;

#[derive(Default)]
struct DisplayState {
    info: super::metadata::Metadata,
    values: HashMap<egui::Id,Option<String>>,
    connections: Vec<Arc<str>>,
    // None means one extraction is already queued on the module thread.
    icons: crate::texture_cache::TextureCache<egui::Id, Option<u64>>,
    generation: u64,
}

impl DisplayState {
    fn set_icon(&mut self, key: egui::Id, texture: Option<egui::TextureHandle>, generation: Option<u64>) {
        self.icons.insert(key, texture, generation);
        self.icons.trim(1024, 64 * 1024 * 1024);
    }
}

struct Worker {
    sender: mpsc::Sender<Job>,
    display: Arc<Mutex<DisplayState>>,
}

#[derive(Clone, Default)]
pub(crate) struct Runtime {
    workers: Arc<Mutex<HashMap<PathBuf, Worker>>>,
    owner: usize,
}

thread_local! {
    static DISPLAY: RefCell<Option<Arc<Mutex<DisplayState>>>> = const { RefCell::new(None) };
    static PROMPT: RefCell<Option<Prompt>> = const { RefCell::new(None) };
    static CANCEL: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub(crate) fn cancelled() -> bool {
    CANCEL.with(|current| current.borrow().as_ref().is_some_and(|flag| flag.load(Ordering::Relaxed)))
}

impl Runtime {
    pub(crate) fn new(owner: Option<HWND>) -> Self {
        Self { owner: owner.map_or(0, |hwnd| hwnd.0 as usize), ..Self::default() }
    }

    pub(crate) fn retain(&self, plugins: &[Plugin]) {
        self.workers.lock().unwrap().retain(|path, _| plugins.iter().any(|plugin| plugin.enabled && plugin.path == *path));
    }

    pub(crate) fn connection(&self, module: &Path, dir: &str, cursor: Option<&str>) -> Option<Arc<str>> {
        let workers = self.workers.lock().unwrap();
        let display = workers.get(module)?.display.lock().unwrap();
        if dir == "\\" {
            display.connections.iter().rev()
                .find(|path| path.strip_prefix('\\') == cursor)
                .or_else(|| display.connections.last()).cloned()
        } else {
            display.connections.iter().filter(|path| in_connection(dir, path))
                .max_by_key(|path| path.len()).cloned()
        }
    }

    // Queue only visible rows. All calls into a module stay on its own thread.
    pub(crate) fn info(&self,module:&Path)->Option<super::metadata::Metadata>{
        let workers=self.workers.lock().unwrap();
        let display=workers.get(module)?.display.lock().unwrap();
        Some(display.info.clone())
    }

    pub(crate) fn value(&self,module:&Path,dir:&str,entry:&crate::vfs::FileEntry,r:crate::plugins::content::Reference,ctx:&egui::Context)->Option<String>{
        if entry.is_parent || !["<fs>","fs",module.file_stem()?.to_str()?].iter().any(|name|name.eq_ignore_ascii_case(&r.plugin)){return None;}
        let workers=self.workers.lock().unwrap();
        let worker=workers.get(module)?;
        let mut display=worker.display.lock().unwrap();
        let generation=display.generation;
        let key=egui::Id::unique((generation,dir,&entry.name,&r));
        if let Some(value)=display.values.get(&key){return value.clone();}
        if display.values.len()>=4096{display.values.clear();}
        display.values.insert(key,None);
        let state=worker.display.clone();
        let name=format!("{dir}{}",entry.name);
        let ctx=ctx.clone();
        let _=worker.sender.send(Box::new(move|session|{
            if state.lock().unwrap().generation!=generation{return;}
            let value=session.ok().and_then(|s|s.content(&name,&r));
            state.lock().unwrap().values.insert(key,value);
            ctx.request_repaint();
        }));
        None
    }

    pub(crate) fn icon(&self, module: &Path, dir: &str, entry: &crate::vfs::FileEntry, ctx: &egui::Context) -> Option<egui::TextureId> {
        self.image(module,dir,entry,ctx,0).map(|p|p.0)
    }

    pub(crate) fn image(&self,module:&Path,dir:&str,entry:&crate::vfs::FileEntry,ctx:&egui::Context,size:i32)->Option<(egui::TextureId,egui::Vec2)> {
        let workers = self.workers.lock().unwrap();
        let worker = workers.get(module)?;
        let mut display = worker.display.lock().unwrap();
        let key = egui::Id::unique((dir, &entry.name, entry.is_dir,size));
        let generation = display.generation;
        // Keep the displayed texture until the plugin has supplied its replacement.
        let current = if let Some(slot) = display.icons.get(&key) {
            let id = slot.texture.as_ref().map(|t|(t.id(),t.resolution_vec2()));
            if slot.state.is_none_or(|value| value == generation) { return id; }
            slot.state = None;
            id
        } else {
            display.set_icon(key, None, None);
            None
        };
        let state = worker.display.clone();
        let path = format!("{dir}{}{}", entry.name, if entry.is_dir { "\\" } else { "" });
        let ctx = ctx.clone();
        let _ = worker.sender.send(Box::new(move |session| {
            if state.lock().unwrap().icons.get(&key).is_none() { return; }
            let image = session.ok().and_then(|session| {
                if size > 0 { session.preview(&path, size) } else { session.icon(&path) }
            });
            let texture = crate::texture_cache::upload(&ctx, image, "WFX");
            let mut display = state.lock().unwrap();
            let generation = display.generation;
            let Some(slot) = display.icons.get(&key) else { return };
            let repaint = texture.is_some() || slot.texture.is_some();
            display.set_icon(key, texture, Some(generation));
            drop(display);
            if repaint { ctx.request_repaint(); }
        }));
        current
    }

    pub(crate) fn run<T: Send + 'static>(
        &self, plugin: Plugin, config: PathBuf, prompt: Option<Prompt>,
        action: impl FnOnce(&Session) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        self.run_cancellable(plugin, config, prompt, None, action)
    }

    pub(crate) fn run_cancellable<T: Send + 'static>(
        &self, plugin: Plugin, config: PathBuf, prompt: Option<Prompt>, cancel: Option<Arc<AtomicBool>>,
        action: impl FnOnce(&Session) -> io::Result<T> + Send + 'static,
    ) -> io::Result<T> {
        let owner = self.owner;
        let sender = self.workers.lock().unwrap().entry(plugin.path.clone()).or_insert_with(|| {
            let (send, receive) = mpsc::channel::<Job>();
            let worker = Worker { sender: send, display: Arc::default() };
            let display = worker.display.clone();
            std::thread::spawn(move || {
                DISPLAY.with(|state| *state.borrow_mut() = Some(display));
                let _dialogs = super::windows_ui::DialogHook::install(owner);
                let mut session = None;
                while let Ok(job) = receive.recv() {
                    if let Some(session) = &session {
                        job(Ok(session));
                        continue;
                    }
                    match Session::open(&plugin, &config) {
                        Ok(open) => job(Ok(session.insert(open))),
                        Err(error) => job(Err(error)),
                    }
                }
                if let Some(session) = session {
                    let paths = DISPLAY.with(|state| state.borrow().as_ref().unwrap().lock().unwrap().connections.clone());
                    for path in paths { let _ = session.disconnect(&path); }
                }
            });
            worker
        }).sender.clone();
        let (reply, result) = mpsc::sync_channel(1);
        sender.send(Box::new(move |session| {
            CANCEL.with(|current| *current.borrow_mut() = cancel);
            PROMPT.with(|current| *current.borrow_mut() = prompt);
            let result = if cancelled() { Err(io::ErrorKind::Interrupted.into()) } else { session.and_then(action) };
            DISPLAY.with(|state| state.borrow().as_ref().unwrap().lock().unwrap().generation += 1);
            let _ = reply.send(result);
            PROMPT.with(|current| *current.borrow_mut() = None);
            CANCEL.with(|current| *current.borrow_mut() = None);
        })).map_err(|_| io::Error::other("The WFX worker is unavailable."))?;
        result.recv().map_err(|_| io::Error::other("The WFX worker stopped."))?
    }
}

pub(crate) fn in_connection(dir: &str, path: &str) -> bool {
    path == "\\" || dir.strip_prefix(path).is_some_and(|tail| tail.is_empty() || tail.starts_with('\\'))
}

fn update_connection(path: &str, connected: bool) {
    let path = if path == "\\" { path } else { path.trim_end_matches('\\') };
    if !path.starts_with('\\') || path.chars().any(char::is_control) { return; }
    DISPLAY.with(|current| {
        let state = current.borrow();
        let Some(display) = state.as_ref() else { return };
        let Ok(mut display) = display.lock() else { return };
        display.connections.retain(|active| **active != *path);
        if connected { display.connections.push(Arc::from(path)); }
    });
}

fn log_event<T: Copy + Default + PartialEq>(kind: i32, text: *mut T, decode: fn(&[T]) -> String) {
    let prefix = match kind { 1 => "CONNECT ", 2 => "DISCONNECT ", _ => return };
    if text.is_null() { return; }
    let Some(len) = (0..8192).find(|&index| unsafe { *text.add(index) == T::default() }) else { return };
    let message = decode(unsafe { std::slice::from_raw_parts(text, len) });
    if let Some(path) = message.strip_prefix(prefix) {
        update_connection(path, kind == 1);
    } else if kind == 2 {
        update_connection(&message, false);
    }
}

extern "system" fn log(_: i32, kind: i32, text: *mut u16) {
    log_event(kind, text, String::from_utf16_lossy);
}

extern "system" fn log_ansi(_: i32, kind: i32, text: *mut u8) {
    log_event(kind, text, ansi_text);
}

pub(super) fn narrow_path(path: &str) -> Option<Vec<u8>> {
    let mut buffer = crate::params::legacy_encode(path, false);
    if buffer.len() >= 1024 || ansi_text(&buffer) != path { return None; }
    buffer.resize(1024, 0);
    Some(buffer)
}

extern "system" fn request(_: i32, kind: i32, title: *mut u16, text: *mut u16, out: *mut u16, capacity: i32) -> i32 {
    ask(kind, title, text, out, capacity, String::from_utf16_lossy, |value| value.encode_utf16().collect())
}

extern "system" fn request_ansi(_: i32, kind: i32, title: *mut u8, text: *mut u8, out: *mut u8, capacity: i32) -> i32 {
    ask(kind, title, text, out, capacity, ansi_text, |value| crate::params::legacy_encode(value, false))
}

fn ask<T: Copy + Default + PartialEq>(
    kind: i32, title: *mut T, text: *mut T, out: *mut T, capacity: i32,
    decode: fn(&[T]) -> String, encode: fn(&str) -> Vec<T>,
) -> i32 {
    if cancelled() { return 0; }
    let prompt = PROMPT.with(|current| current.borrow().clone());
    let Some(prompt) = prompt else { return 0; };
    if !(0..=10).contains(&kind) { return 0; }
    let message_only = kind >= 8;
    if !message_only && (out.is_null() || !(1..=32768).contains(&capacity)) { return 0; }
    let (reply, response) = mpsc::sync_channel(1);
    let limit = if message_only { 0 } else { capacity as usize - 1 };
    let read_text = |ptr: *mut T, max: usize| {
        if ptr.is_null() { return String::new(); }
        let len = (0..max).find(|&index| unsafe { *ptr.add(index) == T::default() }).unwrap_or(max);
        decode(unsafe { std::slice::from_raw_parts(ptr, len) })
    };
    prompt(Request {
        kind, title: read_text(title, 8192), message: read_text(text, 8192), limit, reply,
        text: if message_only || matches!(kind, 2 | 5) { String::new() } else { read_text(out, limit) },
    });
    let Ok(Some(value)) = response.recv() else { return 0; };
    if !message_only {
        let mut encoded = encode(&value);
        if encoded.len() > limit || encoded.contains(&T::default()) || decode(&encoded) != value { return 0; }
        encoded.push(T::default());
        unsafe { std::ptr::copy_nonoverlapping(encoded.as_ptr(), out, encoded.len()); }
    }
    1
}

pub(crate) enum Execution {
    Disconnected(Arc<str>),
    Refresh,
    RefreshBoth,
    TransferSkipped,
    Download,
    Navigate(String),
    MappedFile { path: PathBuf, view:Option<bool> },
    LocalFile { stage: tempfile::TempDir, path: PathBuf, view: Option<bool> },
}

#[repr(C)]
struct RemoteInfo {
    size_low: u32,
    size_high: u32,
    modified: FILETIME,
    attributes: i32,
}

impl From<&crate::vfs::FileEntry> for RemoteInfo {
    fn from(entry: &crate::vfs::FileEntry) -> Self {
        let epoch = std::time::UNIX_EPOCH - std::time::Duration::from_secs(11_644_473_600);
        let ticks = entry.modified.and_then(|time| time.duration_since(epoch).ok())
            .and_then(|duration| (duration.as_nanos() / 100).try_into().ok()).unwrap_or(0_u64);
        Self {
            size_low: entry.size as u32, size_high: (entry.size >> 32) as u32,
            modified: FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 },
            attributes: entry.attrs as i32,
        }
    }
}
pub(crate) struct Session {
    pub(super) module: Module,
    pub(super) background: bool,
    pub(crate) info: super::metadata::Metadata,
}

type Notify<T> = unsafe extern "system" fn(*mut T, i32, i32);

pub(crate) enum Status {
    Wide(Notify<u16>, Vec<u16>, i32),
    Narrow(Notify<u8>, Vec<u8>, i32),
}

impl Status {
    fn notify(&mut self, phase: i32) {
        match self {
            Self::Wide(call, dir, op) => unsafe { call(dir.as_mut_ptr(), phase, *op) },
            Self::Narrow(call, dir, op) => unsafe { call(dir.as_mut_ptr(), phase, *op) },
        }
    }
}

impl Drop for Status {
    fn drop(&mut self) {
        self.notify(1);
    }
}

impl Session {
    pub(super) fn confirm_transfer(&self, message: String) -> io::Result<bool> {
        if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
        let prompt = PROMPT.with_borrow(Clone::clone)
            .ok_or_else(|| io::Error::other("The destination requires confirmation."))?;
        let (reply, response) = mpsc::sync_channel(1);
        prompt(Request { kind: 9, title: "WFX transfer".into(), message, text: String::new(), limit: 0, reply });
        let answer = response.recv().map_err(|_| io::ErrorKind::Interrupted)?;
        if cancelled() { return Err(io::ErrorKind::Interrupted.into()); }
        Ok(answer.is_some())
    }

    pub(super) fn open(plugin: &Plugin, config: &Path) -> io::Result<Self> {
        let module = plugin.load()?;
        let init = module.symbol(b"FsInitW\0").ok_or_else(|| io::Error::other("This view requires a Unicode WFX plugin."))?;
        // Secure FTP calls narrow callbacks even from FsFindFirstW. Register both
        // tables when available, keeping Unicode active for file operations.
        if let Some(narrow) = module.symbol(b"FsInit\0") {
            let narrow = unsafe { std::mem::transmute::<_, Init<u8>>(narrow) };
            unsafe { narrow(0, super::progress, log_ansi, request_ansi); }
        }
        let init = unsafe { std::mem::transmute::<_, Init<u16>>(init) };
        if unsafe { init(0, super::progress, log, request) } != 0 {
            return Err(io::Error::other("WFX initialization failed."));
        }
        module.set_defaults(b"FsSetDefaultParams\0", &config.with_file_name("wfx.ini"), 10);
        crate::plugins::credentials::register(&module,&plugin.path,config,false);
        let mut session=Self{module,background:false,info:Default::default()};
        session.info=session.metadata();
        DISPLAY.with_borrow(|d|if let Some(display)=d {display.lock().unwrap().info=session.info.clone();});
        Ok(session)
    }

    pub(super) fn symbol(&self, name: &'static [u8]) -> io::Result<unsafe extern "system" fn() -> isize> {
        self.module.symbol(name).ok_or_else(|| {
            io::Error::new(io::ErrorKind::Unsupported, format!("The WFX plugin does not implement {}.", String::from_utf8_lossy(&name[..name.len()-1])))
        })
    }

    // A background transfer shares the initialized DLL, but has its own thread,
    // callback context and balanced status notifications. Keep the owner alive until join.
    pub(super) fn background(&self, plugin:Plugin, transfer:super::Transfer)->io::Result<Execution>{
        let display=DISPLAY.with_borrow(Clone::clone);
        let cancel=CANCEL.with_borrow(Clone::clone);
        let prompt=PROMPT.with_borrow(Clone::clone);
        let info=self.info.clone();
        let owner=unsafe{windows::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow()}.0 as usize;
        std::thread::Builder::new().spawn(move||{
            DISPLAY.set(display);
            CANCEL.set(cancel);
            PROMPT.set(prompt);
            let _dialogs=super::windows_ui::DialogHook::install(owner);
            let session=Self{module:plugin.load()?,info,background:true};
            transfer.run(&session)
        })?.join().map_err(|_|io::Error::other("WFX background worker stopped."))?
    }

    pub(crate) fn status(&self, dir: &str, operation: i32) -> Option<Status> {
        if self.background && matches!(operation,2|4){return None;}
        let mut status = if let Some(call) = self.module.symbol(b"FsStatusInfoW\0") {
            let notify = unsafe { std::mem::transmute::<_, Notify<u16>>(call) };
            Status::Wide(notify, path_buffer(dir).ok()?, operation)
        } else {
            let call = self.module.symbol(b"FsStatusInfo\0")?;
            let notify = unsafe { std::mem::transmute::<_, Notify<u8>>(call) };
            Status::Narrow(notify, narrow_path(dir)?, operation)
        };
        status.notify(0);
        Some(status)
    }

    pub(crate) fn execute(&self, owner: usize, path: &str, verb: &str) -> io::Result<Execution> {
        type Execute<T> = unsafe extern "system" fn(HWND, *mut T, *mut T) -> i32;
        let _status = self.status(parent(path), 11);
        let owner = HWND(owner as *mut _);
        let (code, target) = if let Some(symbol) = self.module.symbol(b"FsExecuteFileW\0") {
            let execute: Execute<u16> = unsafe { std::mem::transmute(symbol) };
            let mut path = path_buffer(path)?;
            let mut verb = crate::win::wide(verb);
            let code = unsafe { execute(owner, path.as_mut_ptr(), verb.as_mut_ptr()) };
            let target = if code == -2 {
                let end = path.iter().position(|&word| word == 0).ok_or(io::ErrorKind::InvalidData)?;
                Some(String::from_utf16(&path[..end]).map_err(io::Error::other)?)
            } else {
                None
            };
            (code, target)
        } else {
            let execute: Execute<u8> = unsafe { std::mem::transmute(self.symbol(b"FsExecuteFile\0")?) };
            let mut path = narrow_path(if path == "\\" { path } else { path.trim_end_matches('\\') })
                .ok_or(io::ErrorKind::InvalidInput)?;
            let mut verb = narrow_path(verb).ok_or(io::ErrorKind::InvalidInput)?;
            let code = unsafe { execute(owner, path.as_mut_ptr(), verb.as_mut_ptr()) };
            let target = if code == -2 {
                let end = path.iter().position(|&byte| byte == 0).ok_or(io::ErrorKind::InvalidData)?;
                Some(ansi_text(&path[..end]))
            } else {
                None
            };
            (code, target)
        };
        match code {
            0 => Ok(Execution::Refresh),
            -1 => Ok(Execution::Download),
            -2 => target.filter(|path| !path.is_empty()).map(Execution::Navigate)
                .ok_or_else(|| io::ErrorKind::InvalidData.into()),
            _ => Err(io::Error::other("The WFX plugin could not complete the command.")),
        }
    }

    pub(crate) fn mkdir(&self, path: &str) -> io::Result<()> {
        let _status = self.status(parent(path), 10);
        let mut path = path_buffer(path)?;
        let mkdir = unsafe { std::mem::transmute::<_, unsafe extern "system" fn(*mut u16) -> i32>(self.symbol(b"FsMkDirW\0")?) };
        if unsafe { mkdir(path.as_mut_ptr()) } == 0 {
            return Err(io::Error::other("The WFX plugin did not create the folder or connection."));
        }
        Ok(())
    }

    pub(crate) fn fetch(&self, remote: &str, entry: &crate::vfs::FileEntry, destination: &Path) -> io::Result<()> {
        type Get = unsafe extern "system" fn(*mut u16, *mut u16, i32, *mut RemoteInfo) -> i32;
        let get = unsafe { std::mem::transmute::<_, Get>(self.symbol(b"FsGetFileW\0")?) };
        let _status = self.status(parent(remote), 2);
        let mut remote = path_buffer(remote)?;
        let mut local = path_buffer(destination.to_str().ok_or(io::ErrorKind::InvalidInput)?)?;
        transfer_result(unsafe { get(remote.as_mut_ptr(), local.as_mut_ptr(), 0, &mut RemoteInfo::from(entry)) })?;
        let metadata = destination.symlink_metadata().map_err(|error|
            io::Error::other(format!("The WFX plugin did not write the local file: {error}")))?;
        if !metadata.is_file() || crate::safe_output::is_reparse(&metadata) {
            return Err(io::Error::other("The WFX plugin did not write a regular file."));
        }
        Ok(())
    }

    pub(crate) fn fetch_temp(&self, remote: &str, entry: &crate::vfs::FileEntry, view: Option<bool>) -> io::Result<Execution> {
        if let Some(path)=self.local(remote) {return Ok(Execution::MappedFile{path,view});}
        let stage = tempfile::Builder::new().prefix("mcommander-wfx-").tempdir()?;
        let path = crate::archive::safe_join(stage.path(), &entry.name).ok_or(io::ErrorKind::InvalidInput)?;
        self.fetch(remote, entry, &path)?;
        Ok(Execution::LocalFile { stage, path, view })
    }

    pub(crate) fn put(&self, source: &Path, remote: &str) -> io::Result<()> {
        type Put = unsafe extern "system" fn(*mut u16, *mut u16, i32) -> i32;
        let put = unsafe { std::mem::transmute::<_, Put>(self.symbol(b"FsPutFileW\0")?) };
        let _status = self.status(parent(remote), 4);
        let mut local = path_buffer(source.to_str().ok_or(io::ErrorKind::InvalidInput)?)?;
        let mut remote = path_buffer(remote)?;
        transfer_result(unsafe { put(local.as_mut_ptr(), remote.as_mut_ptr(), 0) })
    }

    pub(crate) fn rename(&self, from: &str, to: &str, entry: &crate::vfs::FileEntry, moving: bool) -> io::Result<()> {
        type Rename = unsafe extern "system" fn(*mut u16, *mut u16, i32, i32, *mut RemoteInfo) -> i32;
        let rename = unsafe { std::mem::transmute::<_, Rename>(self.symbol(b"FsRenMovFileW\0")?) };
        let _status = self.status(parent(from), 6);
        let mut from = path_buffer(from)?;
        let mut to = path_buffer(to)?;
        transfer_result(unsafe { rename(from.as_mut_ptr(), to.as_mut_ptr(), i32::from(moving), 0, &mut RemoteInfo::from(entry)) })
    }

    pub(crate) fn delete(&self, path: &str, folder: bool) -> io::Result<()> {
        let name: &'static [u8] = if folder { b"FsRemoveDirW\0" } else { b"FsDeleteFileW\0" };
        let delete = unsafe { std::mem::transmute::<_, unsafe extern "system" fn(*mut u16) -> i32>(self.symbol(name)?) };
        let _status = self.status(parent(path), 8);
        let mut path = path_buffer(path)?;
        if unsafe { delete(path.as_mut_ptr()) } != 0 { Ok(()) } else { Err(io::Error::other("The WFX plugin could not delete this item.")) }
    }

    pub(crate) fn disconnect(&self, path: &str) -> io::Result<()> {
        let result = if let Some(call) = self.module.symbol(b"FsDisconnectW\0") {
            let disconnect = unsafe { std::mem::transmute::<_, unsafe extern "system" fn(*mut u16) -> i32>(call) };
            unsafe { disconnect(path_buffer(path)?.as_mut_ptr()) }
        } else {
            let call = self.symbol(b"FsDisconnect\0")?;
            let disconnect = unsafe { std::mem::transmute::<_, unsafe extern "system" fn(*mut u8) -> i32>(call) };
            let mut path = narrow_path(path).ok_or(io::ErrorKind::InvalidInput)?;
            unsafe { disconnect(path.as_mut_ptr()) }
        };
        if result == 0 { return Err(io::Error::other("The WFX plugin could not disconnect.")); }
        update_connection(path, false);
        Ok(())
    }
}

fn parent(path: &str) -> &str {
    path.rfind('\\').map_or("\\", |index| &path[..=index])
}

fn transfer_result(status: i32) -> io::Result<()> {
    let kind = match status {
        0 => return Ok(()),
        1 | 7 => io::ErrorKind::AlreadyExists,
        2 => io::ErrorKind::NotFound,
        5 => io::ErrorKind::Interrupted,
        6 => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    Err(io::Error::new(kind, format!("WFX file operation failed ({status}): {kind}.")))
}
pub(super) fn path_buffer(path: &str) -> io::Result<Vec<u16>> {
    raw_buffer(if path == "\\" { path } else { path.trim_end_matches('\\') })
}

pub(super) fn raw_buffer(path: &str) -> io::Result<Vec<u16>> {
    let mut buffer = crate::win::wide(path);
    if buffer.len() > 1024 || buffer[..buffer.len()-1].contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Invalid WFX path."));
    }
    buffer.resize(1024, 0);
    Ok(buffer)
}

#[test]
fn wfx_unicode_listing_plugin_can_export_ansi_execute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Mixed.wfx64");
    let fixture = crate::plugins::tests::build_fixture_with(dir.path(), &["--cfg", "wfx_narrow_execute"]);
    std::fs::copy(fixture, &path).unwrap();
    let plugin = Plugin::new(path, crate::plugins::Kind::FileSystem, true);
    Runtime::default().run(plugin, dir.path().join("mcommander.ini"), None, |session| {
        assert!(matches!(session.execute(0, "\\file.tmp", "open")?, Execution::Navigate(path) if path == "\\cache"));
        assert!(session.execute(0, "\\file.tmp", "properties").is_err());
        Ok(())
    }).unwrap();
}

#[test]
fn wfx_log_selects_the_exact_connection_and_tracks_independent_roots() {
    let runtime = Runtime::default();
    let module = Path::new("test.wfx64");
    let display = Arc::default();
    DISPLAY.with(|state| *state.borrow_mut() = Some(Arc::clone(&display)));
    runtime.workers.lock().unwrap().insert(module.to_owned(), Worker {
        sender: mpsc::channel().0, display,
    });
    let emit = |kind, text: &str| log(0, kind, crate::win::wide(text).as_mut_ptr());
    emit(1, "invalid");
    emit(3, "CONNECT \\unrelated");
    assert!(runtime.connection(module, "\\", None).is_none());
    emit(1, "CONNECT \\Server");
    emit(1, "CONNECT \\Server.andrei");
    assert_eq!(runtime.connection(module, "\\", Some("Server")).as_deref(), Some("\\Server"));
    assert_eq!(runtime.connection(module, "\\Server.andrei\\etc\\", None).as_deref(), Some("\\Server.andrei"));
    assert!(runtime.connection(module, "\\Server2\\", None).is_none());
    emit(2, "DISCONNECT \\Server.andrei");
    assert_eq!(runtime.connection(module, "\\", None).as_deref(), Some("\\Server"));
    emit(2, "DISCONNECT \\Server");
    emit(1, "CONNECT \\");
    assert_eq!(runtime.connection(module, "\\docs\\", None).as_deref(), Some("\\"));
    emit(2, "DISCONNECT \\");
    assert!(runtime.connection(module, "\\", None).is_none());
    DISPLAY.with(|state| *state.borrow_mut() = None);
}

#[test]
fn wfx_password_callbacks_obey_capacity_and_leave_buffers_intact_on_cancel() {
    let (sender, receiver) = mpsc::channel::<Option<String>>();
    let replies = Mutex::new(receiver);
    let (observed, requests) = mpsc::channel();
    let prompt: Prompt = Arc::new(move |req| {
        let _ = observed.send((req.kind, req.limit, req.text));
        let _ = req.reply.send(replies.lock().unwrap().try_recv().unwrap_or_default());
    });
    PROMPT.with(|current| *current.borrow_mut() = Some(prompt));
    let mut bytes = *b"old\0!";
    let mut wide = [65u16, 0, 0, 99];
    let null = std::ptr::null_mut;
    for reply in [None, Some("toolong".to_owned()), Some("a\0b".to_owned())] {
        sender.send(reply).unwrap();
        assert_eq!(request_ansi(0, 2, null(), null(), bytes.as_mut_ptr(), 4), 0);
        assert_eq!(requests.try_recv().unwrap(), (2, 3, String::new()));
        assert_eq!(&bytes, b"old\0!");
    }
    sender.send(Some("new".to_owned())).unwrap();
    assert_eq!(request_ansi(0, 2, null(), null(), bytes.as_mut_ptr(), 4), 1);
    assert_eq!(&bytes, b"new\0!");
    let null = std::ptr::null_mut;
    for (reply, result) in [("🔑x", 0), ("🔑", 1)] {
        sender.send(Some(reply.to_owned())).unwrap();
        assert_eq!(request(0, 5, null(), null(), wide.as_mut_ptr(), 3), result);
        if result == 0 { assert_eq!(wide, [65, 0, 0, 99]); }
    }
    assert_eq!(wide, [0xd83d, 0xdd11, 0, 99]);
    PROMPT.with(|current| *current.borrow_mut() = None);
}

#[test]
fn panel_cache_bounds_wfx_previews_and_keeps_the_current_generation() {
    let ctx = egui::Context::default();
    let mut display = DisplayState::default();
    let image = egui::ColorImage::filled([512, 512], egui::Color32::WHITE);
    let texture = ctx.load_texture("WFX", image, egui::TextureOptions::LINEAR);
    // Charge a MiB for each slot without uploading 128 identical bitmaps.
    for i in 0..128 {
        display.set_icon(egui::Id::unique(i), Some(texture.clone()), Some(i));
    }
    assert!(display.icons.get(&egui::Id::unique(0u64)).is_none());
    let newest = display.icons.get(&egui::Id::unique(127u64)).unwrap();
    assert_eq!(newest.state, Some(127));
    assert_eq!(newest.texture.as_ref().unwrap().id(), texture.id());
    ctx.tex_manager().write().take_delta().clear();
}
