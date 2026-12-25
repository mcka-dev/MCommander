//! Navigation requests between MCommander windows in the same Windows session.

use crate::panel::Side;
use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, SetLastError, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetPropW, IsIconic, RemovePropW, SMTO_ABORTIFHUNG, SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow,
    SetPropW, ShowWindowAsync, WM_COPYDATA, WM_NCDESTROY,
};
use windows::core::{BOOL, PCWSTR};

const MESSAGE: usize = 0x4D43_4E01;
const MAX_REQUEST: usize = 256 * 1024;
const MAX_QUEUED: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TabOpen {
    #[default]
    Current,
    New,
    Background,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Navigation {
    pub paths: [Option<String>; 2],
    pub parent: bool,
    pub focus_archive: bool,
    pub source_target: bool,
    pub side: Option<Side>,
    pub tab: TabOpen,
}

impl Navigation {
    fn encode(&self) -> Vec<u8> {
        let flags = (self.parent as u8) | ((self.focus_archive as u8) << 1) | ((self.source_target as u8) << 2);
        let side = match self.side { None => 0, Some(Side::Left) => 1, Some(Side::Right) => 2 };
        let tab = match self.tab { TabOpen::Current => 0, TabOpen::New => 1, TabOpen::Background => 2 };
        let mut bytes = vec![flags, side, tab];
        bytes.extend(self.paths[0].as_deref().unwrap_or_default().as_bytes());
        bytes.push(0);
        bytes.extend(self.paths[1].as_deref().unwrap_or_default().as_bytes());
        bytes
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let [flags @ 0..=7, side, tab, rest @ ..] = bytes else { return None };
        let side = match side { 0 => None, 1 => Some(Side::Left), 2 => Some(Side::Right), _ => return None };
        let tab = match tab { 0 => TabOpen::Current, 1 => TabOpen::New, 2 => TabOpen::Background, _ => return None };
        let (left, right) = std::str::from_utf8(rest).ok()?.split_once('\0')?;
        if right.contains('\0') { return None; }
        let paths = [left, right].map(|path| (!path.is_empty()).then(|| path.to_owned()));
        Some(Self { paths, parent: flags & 1 != 0, focus_archive: flags & 2 != 0, source_target: flags & 4 != 0, side, tab })
    }
}

pub struct Profile(Vec<u16>);

impl Profile {
    pub fn new(settings: &Path, ftp_settings: Option<&Path>) -> Self {
        fn path_key(path: &Path) -> String {
            let path = std::fs::canonicalize(path).or_else(|_| std::path::absolute(path)).unwrap_or_else(|_| path.to_owned());
            let path = path.to_string_lossy();
            let (prefix, rest) = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
                (r"\\", rest)
            } else {
                ("", path.strip_prefix(r"\\?\").unwrap_or(&path))
            };
            format!("{prefix}{rest}").to_lowercase()
        }
        let mut key = DefaultHasher::new();
        path_key(settings).hash(&mut key);
        ftp_settings.map(path_key).hash(&mut key);
        Self(format!("Local\\MCommander.Navigation.v1.{:016x}", key.finish()).encode_utf16().chain([0]).collect())
    }

    pub fn lock(&self) -> Result<StartupLock, String> {
        let lock = unsafe { CreateMutexW(None, false, PCWSTR(self.0.as_ptr())) }.map_err(|error| error.to_string())?;
        match unsafe { WaitForSingleObject(lock, 10_000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(StartupLock(lock)),
            _ => {
                unsafe { let _ = CloseHandle(lock); }
                Err("Timeout while waiting for the MCommander window to start.".into())
            }
        }
    }

    pub fn forward(&self, request: &Navigation) -> Result<bool, String> {
        struct Find<'a> { profile: &'a Profile, window: HWND }
        unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> BOOL {
            let search = unsafe { &mut *(data.0 as *mut Find<'_>) };
            if unsafe { GetPropW(window, PCWSTR(search.profile.0.as_ptr())) }.is_invalid() { return BOOL(1); }
            search.window = window;
            BOOL(0)
        }
        let mut search = Find { profile: self, window: HWND::default() };
        unsafe { let _ = EnumWindows(Some(visit), LPARAM((&mut search as *mut Find<'_>) as isize)); }
        if search.window.is_invalid() { return Ok(false); }
        let mut bytes = request.encode();
        if bytes.len() > MAX_REQUEST { return Err("The startup paths are too long.".into()); }
        let data = COPYDATASTRUCT { dwData: MESSAGE, cbData: bytes.len() as u32, lpData: bytes.as_mut_ptr().cast() };
        let mut accepted = 0;
        let sent = unsafe {
            SendMessageTimeoutW(search.window, WM_COPYDATA, WPARAM(0), LPARAM((&data as *const COPYDATASTRUCT) as isize),
                SMTO_ABORTIFHUNG, 3000, Some(&mut accepted))
        };
        if sent.0 == 0 || accepted == 0 {
            return Err("The running MCommander window could not accept the request.".into());
        }
        if request.tab != TabOpen::Background {
            unsafe {
                if IsIconic(search.window).as_bool() { let _ = ShowWindowAsync(search.window, SW_RESTORE); }
                let _ = SetForegroundWindow(search.window);
            }
        }
        Ok(true)
    }
}

pub struct StartupLock(HANDLE);

impl Drop for StartupLock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct Number(u16, HANDLE);

impl Number {
    pub fn claim() -> Option<Self> {
        Self::claim_in("Local\\MCommander.InstanceNumber.v1")
    }

    fn claim_in(namespace: &str) -> Option<Self> {
        for number in 1..=1024 {
            let name = super::wide(&format!("{namespace}.{number}"));
            unsafe {
                SetLastError(ERROR_SUCCESS);
                let handle = CreateMutexW(None, false, PCWSTR(name.as_ptr())).ok()?;
                if GetLastError() != ERROR_ALREADY_EXISTS { return Some(Self(number, handle)); }
                let _ = CloseHandle(handle);
            }
        }
        None
    }

    pub fn get(&self) -> u16 { self.0 }
}

impl Drop for Number {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.1); }
    }
}

struct Receiver {
    profile: Profile,
    context: egui::Context,
    queue: RefCell<VecDeque<Navigation>>,
}

pub struct Registration {
    window: HWND,
    receiver: Box<Receiver>,
}

impl Registration {
    pub fn new(window: HWND, profile: Profile, context: egui::Context) -> windows::core::Result<Self> {
        let registration = Self { window, receiver: Box::new(Receiver { profile, context, queue: RefCell::default() }) };
        let ptr = &*registration.receiver as *const Receiver;
        unsafe {
            SetWindowSubclass(window, Some(window_proc), MESSAGE, ptr as usize).ok()?;
            if let Err(error) = SetPropW(window, PCWSTR(registration.receiver.profile.0.as_ptr()), Some(HANDLE(ptr.cast_mut().cast()))) {
                let _ = RemoveWindowSubclass(window, Some(window_proc), MESSAGE);
                return Err(error);
            }
        }
        Ok(registration)
    }

    pub fn next(&self) -> Option<Navigation> {
        self.receiver.queue.borrow_mut().pop_front()
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let name = PCWSTR(self.receiver.profile.0.as_ptr());
        unsafe {
            if GetPropW(self.window, name) == HANDLE((&*self.receiver as *const Receiver).cast_mut().cast()) {
                let _ = RemovePropW(self.window, name);
                let _ = RemoveWindowSubclass(self.window, Some(window_proc), MESSAGE);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_instance_numbers_are_unique_and_released_after_exit() {
        let directory = tempfile::tempdir().unwrap();
        let namespace = format!("Local\\MCommander.InstanceNumberTest.{}", directory.path().file_name().unwrap().to_string_lossy());
        let one = Number::claim_in(&namespace).unwrap();
        let two = Number::claim_in(&namespace).unwrap();
        assert_eq!((one.get(), two.get()), (1, 2));
        drop(one);
        assert_eq!(Number::claim_in(&namespace).unwrap().get(), 1);
    }

    #[test]
    fn startup_payload_rejects_bad_flags_extra_paths_and_invalid_utf8() {
        for bytes in [&[8, 0, 0, 0][..], &[0, 0, 3, 0], &[0, 0, 0, 0, 0], &[0, 0, 0, 0, 255]] {
            assert!(Navigation::decode(bytes).is_none());
        }
    }

    #[test]
    fn startup_lock_and_window_forward_requests_to_only_the_matching_profile() {
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PostMessageW, WINDOW_EX_STYLE,
            WINDOW_STYLE, WM_APP,
        };
        use windows::core::w;

        let directory = tempfile::tempdir().unwrap();
        let ini = directory.path().join("profile.ini");
        let profile = Profile::new(&ini, None);
        assert!(!profile.forward(&Navigation::default()).unwrap());
        let (ready, window) = mpsc::channel();
        let (received, decoded) = mpsc::channel();
        let startup_ini = ini.clone();
        let thread = std::thread::spawn(move || {
            let profile = Profile::new(&startup_ini, None);
            let lock = profile.lock().unwrap();
            let window = unsafe {
                CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("MCommander instance test"), WINDOW_STYLE(0),
                    0, 0, 1, 1, None, None, None, None)
            }.unwrap();
            let registration = Registration::new(window, profile, egui::Context::default()).unwrap();
            ready.send(window.0 as usize).unwrap();
            drop(lock);
            let mut message = MSG::default();
            while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
                if message.message == WM_APP { break; }
                unsafe { DispatchMessageW(&message); }
            }
            received.send(registration.next()).unwrap();
            drop(registration);
            unsafe { DestroyWindow(window).unwrap(); }
        });
        let window = HWND(window.recv_timeout(Duration::from_secs(5)).unwrap() as *mut _);
        let request = Navigation {
            paths: [Some(r"C:\каталог Ⅳ".into()), None], tab: TabOpen::Background,
            source_target: true, side: Some(Side::Right), ..Navigation::default()
        };
        {
            let _lock = profile.lock().unwrap();
            assert!(!Profile::new(&ini, Some(&ini)).forward(&request).unwrap());
            assert!(profile.forward(&request).unwrap());
        }
        unsafe { PostMessageW(Some(window), WM_APP, WPARAM(0), LPARAM(0)).unwrap(); }
        assert_eq!(decoded.recv_timeout(Duration::from_secs(5)).unwrap(), Some(request));
        thread.join().unwrap();
        assert!(!profile.forward(&Navigation::default()).unwrap());
    }
}

unsafe extern "system" fn window_proc(window: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM, _: usize, receiver: usize) -> LRESULT {
    let receiver = unsafe { &*(receiver as *const Receiver) };
    if msg == WM_NCDESTROY {
        unsafe {
            let _ = RemovePropW(window, PCWSTR(receiver.profile.0.as_ptr()));
            let _ = RemoveWindowSubclass(window, Some(window_proc), MESSAGE);
        }
    } else if msg == WM_COPYDATA && lparam.0 != 0 {
        let data = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
        if data.dwData == MESSAGE && !data.lpData.is_null() && (4..=MAX_REQUEST as u32).contains(&data.cbData) {
            let bytes = unsafe { std::slice::from_raw_parts(data.lpData.cast(), data.cbData as usize) };
            if let Some(request) = Navigation::decode(bytes) {
                let mut queue = receiver.queue.borrow_mut();
                if queue.len() == MAX_QUEUED { return LRESULT(0); }
                queue.push_back(request);
                drop(queue);
                receiver.context.request_repaint();
                return LRESULT(1);
            }
        }
    }
    unsafe { DefSubclassProc(window, msg, wparam, lparam) }
}
