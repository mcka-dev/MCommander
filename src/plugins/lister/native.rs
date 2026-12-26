use super::Input;
use crate::plugins::Module;
use std::cell::RefCell;
use std::sync::Mutex;
use windows::Win32::Foundation::RECT;

type Notify = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> i32;
type Command = unsafe extern "system" fn(HWND, i32, i32) -> i32;
type Search = unsafe extern "system" fn(HWND, *mut u16, i32) -> i32;
type Dialog = unsafe extern "system" fn(HWND, i32) -> i32;
type Print = unsafe extern "system" fn(HWND, *mut u16, *mut u16, i32, *mut RECT) -> i32;

#[derive(Default)]
pub(crate) struct Updates {
    pub percent: Option<u16>,
    pub font: Option<u16>,
    pub wrap: Option<bool>,
    pub fit: Option<u16>,
    pub center: Option<bool>,
    pub next: bool,
    pub focus: bool,
    context: Option<(egui::Context, egui::ViewportId)>,
}

impl Updates {
    fn receive(&mut self, w: usize) -> bool {
        let value = w as u16;
        match (w >> 16) as u16 {
            0xfffe if value <= 100 => self.percent = Some(value),
            0xfffd => self.font = Some(value),
            0xfffc => self.wrap = Some(value != 0),
            0xfffb => self.fit = Some(value),
            0xfffa if value == 0 => self.next = true,
            0xfff9 => self.center = Some(value != 0),
            0xfff8 => self.focus = true,
            _ => return false,
        }
        if let Some((ctx, viewport)) = &self.context {
            ctx.request_repaint_of(*viewport);
        }
        true
    }
}
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::Relaxed},
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Globalization::{CP_ACP, GetACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, RDW_ALLCHILDREN, RDW_UPDATENOW, RGN_DIFF, RGN_ERROR,
    RedrawWindow, SetWindowRgn,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, GetKeyState, SetFocus, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCSTR, PCWSTR, w};

const ID: usize = 0x574c58;
const FORCE_SHOW: i32 = 16;
type LoadW = unsafe extern "system" fn(HWND, *mut u16, i32) -> HWND;
type LoadA = unsafe extern "system" fn(HWND, *mut u8, i32) -> HWND;
type CloseWindow = unsafe extern "system" fn(HWND);

struct Live {
    child: HWND,
    close: CloseWindow,
    _module: Module,
    notify: Option<Notify>,
    updates: Arc<Mutex<Updates>>,
    alive: Arc<AtomicBool>,
}

pub(crate) struct Host {
    hwnd: usize,
    child: usize,
    thread: u32,
    updates: Arc<Mutex<Updates>>,
    command: Option<Command>,
    dialog: Option<Dialog>,
    search: Option<Search>,
    print: Option<Print>,
    previous: [i32; 4],
    popup_clip: Option<PopupClip>,
    visible: bool,
    alive: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PopupClip {
    size: [i32; 2],
    cutout: [i32; 4],
}

fn hwnd(handle: usize) -> HWND {
    HWND(handle as _)
}

pub(super) fn bounds(rect: egui::Rect, scale: f32) -> [i32; 4] {
    let px = |value: f32| (value * scale).round() as i32;
    [
        px(rect.left()),
        px(rect.top()),
        px(rect.right()) - px(rect.left()),
        px(rect.bottom()) - px(rect.top()),
    ]
}

impl Host {
    pub fn open(
        parent: HWND,
        bounds: [i32; 4],
        module: Module,
        path: &Path,
        config: &Path,
        force: bool,
        quick: bool,
        params: i32,
    ) -> io::Result<Self> {
        unsafe extern "system" fn destroy(child: HWND) {
            let _ = unsafe { DestroyWindow(child) };
        }
        let close = module
            .symbol(b"ListCloseWindow\0")
            .map(|symbol| unsafe { std::mem::transmute::<_, CloseWindow>(symbol) })
            .unwrap_or(destroy);
        let command = module
            .symbol(b"ListSendCommand\0")
            .map(|f| unsafe { std::mem::transmute::<_, Command>(f) });
        let dialog = module
            .symbol(b"ListSearchDialog\0")
            .map(|f| unsafe { std::mem::transmute::<_, Dialog>(f) });
        let search = module
            .symbol(b"ListSearchTextW\0")
            .map(|f| unsafe { std::mem::transmute::<_, Search>(f) });
        let print = module
            .symbol(b"ListPrintW\0")
            .map(|f| unsafe { std::mem::transmute::<_, Print>(f) });
        let notify = module
            .symbol(b"ListNotificationReceived\0")
            .map(|f| unsafe { std::mem::transmute::<_, Notify>(f) });
        let [x, y, width, height] = bounds;
        if width <= 0 || height <= 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                x,
                y,
                width,
                height,
                Some(parent),
                None,
                None,
                None,
            )
        }
        .map_err(io::Error::other)?;
        let mut path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let focus = quick
            .then(|| unsafe { GetFocus() })
            .filter(|window| !window.0.is_null());
        let flags = params | if force { FORCE_SHOW } else { 0 };
        module.set_defaults(b"ListSetDefaultParams\0", config, 13);
        let updates = Arc::<Mutex<Updates>>::default();
        if !unsafe {
            SetWindowSubclass(parent, Some(loading_proc), ID, Arc::as_ptr(&updates) as usize).as_bool()
        } {
            let _ = unsafe { DestroyWindow(parent) };
            return Err(io::Error::last_os_error());
        }
        let child = if let Some(symbol) = module.symbol(b"ListLoadW\0") {
            let load: LoadW = unsafe { std::mem::transmute(symbol) };
            unsafe { load(parent, path.as_mut_ptr(), flags) }
        } else if let (Some(symbol), Some(mut ansi)) = (module.symbol(b"ListLoad\0"), ansi(&path)) {
            let load: LoadA = unsafe { std::mem::transmute(symbol) };
            unsafe { load(parent, ansi.as_mut_ptr(), flags) }
        } else {
            let _ = unsafe { DestroyWindow(parent) };
            return Err(io::Error::other(
                "The ANSI-only plugin cannot read this Unicode path.",
            ));
        };
        unsafe {
            let _ = RemoveWindowSubclass(parent, Some(loading_proc), ID);
        }
        if let Some(window) = focus {
            unsafe {
                let _ = SetFocus(Some(window));
            }
        }
        if child.0.is_null() || !unsafe { IsChild(parent, child).as_bool() } {
            // Never destroy a foreign HWND returned by a broken plugin.
            let _ = unsafe { DestroyWindow(parent) };
            return Err(io::Error::other("The plugin could not display this file."));
        }
        let alive = Arc::new(AtomicBool::new(true));
        let data = Box::into_raw(Box::new(Live {
            child,
            close,
            _module: module,
            notify,
            updates: updates.clone(),
            alive: alive.clone(),
        }));
        if !unsafe { SetWindowSubclass(parent, Some(container_proc), ID, data as usize).as_bool() } {
            let state = unsafe { Box::from_raw(data) };
            unsafe {
                close(state.child);
                let _ = DestroyWindow(parent);
            }
            return Err(io::Error::last_os_error());
        }
        HOTKEYS.with_borrow_mut(|hook| hook.add(parent, quick));
        Ok(Self {
            hwnd: parent.0 as usize,
            child: child.0 as usize,
            command,
            dialog,
            search,
            print,
            updates,
            thread: unsafe { GetCurrentThreadId() },
            previous: [0; 4],
            popup_clip: None,
            visible: false,
            alive,
        })
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Relaxed)
    }

    fn ready(&self) -> bool {
        self.alive() && self.thread == unsafe { GetCurrentThreadId() }
    }

    pub fn command(&self, op: i32, param: i32) -> bool {
        self.ready()
            && self
                .command
                .is_some_and(|f| unsafe { f(hwnd(self.child), op, param) == 0 })
    }

    pub fn search(&self, text: &str, flags: i32) -> bool {
        if text.contains('\0') {
            return false;
        }
        self.ready()
            && self.search.is_some_and(|f| {
                let mut query: Vec<_> = text.encode_utf16().chain([0]).collect();
                unsafe { f(hwnd(self.child), query.as_mut_ptr(), flags) == 0 }
            })
    }

    pub fn dialog(&self, next: bool) -> bool {
        self.ready()
            && self
                .dialog
                .is_some_and(|f| unsafe { f(hwnd(self.child), next as i32) == 0 })
    }

    pub fn print(&self, path: &Path) -> bool {
        self.ready()
            && self.print.is_some_and(|f| {
                let mut name = crate::win::wide_path(path);
                let mut margins = RECT {
                    left: 100,
                    top: 100,
                    right: 100,
                    bottom: 100,
                };
                unsafe {
                    f(
                        hwnd(self.child),
                        name.as_mut_ptr(),
                        std::ptr::null_mut(),
                        0,
                        &mut margins,
                    ) == 0
                }
            })
    }

    pub fn take_updates(&self) -> Updates {
        let mut state = self.updates.lock().unwrap();
        let context = state.context.take();
        std::mem::replace(
            &mut *state,
            Updates {
                context,
                ..Default::default()
            },
        )
    }

    pub fn next(&self, module: &Module, path: &Path, params: i32) -> bool {
        if !self.alive() || self.thread != unsafe { GetCurrentThreadId() } {
            return false;
        }
        let parent = hwnd(self.hwnd);
        let child = hwnd(self.child);
        let mut path = crate::win::wide_path(path);
        let rc = if let Some(symbol) = module.symbol(b"ListLoadNextW\0") {
            let next: unsafe extern "system" fn(HWND, HWND, *mut u16, i32) -> i32 =
                unsafe { std::mem::transmute(symbol) };
            unsafe { next(parent, child, path.as_mut_ptr(), params) }
        } else if let Some(symbol) = module.symbol(b"ListLoadNext\0")
            && let Some(mut path) = ansi(&path)
        {
            let next: unsafe extern "system" fn(HWND, HWND, *mut u8, i32) -> i32 =
                unsafe { std::mem::transmute(symbol) };
            unsafe { next(parent, child, path.as_mut_ptr(), params) }
        } else {
            return false;
        };
        rc == 0 && self.alive() && unsafe { IsChild(parent, child).as_bool() }
    }

    pub fn layout(&mut self, area: [i32; 4], ctx: &egui::Context, popup: Option<egui::Rect>) {
        let [x, y, width, height] = area;
        if width <= 0 || height <= 0 {
            self.hide();
            return;
        }
        let parent = hwnd(self.hwnd);
        let child = hwnd(self.child);
        if self.previous != area {
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            unsafe {
                let _ = SetWindowPos(parent, None, x, y, width, height, flags);
                let _ = SetWindowPos(child, None, 0, 0, width, height, flags);
            }
            self.previous = area;
        }
        self.updates
            .lock()
            .unwrap()
            .context
            .get_or_insert_with(|| (ctx.clone(), ctx.viewport_id()));
        self.update_target(|target| {
            target.popup_open = popup.is_some();
            if target.context.is_none() {
                target.context = Some((ctx.clone(), ctx.viewport_id()));
            }
        });
        self.clip_for_popup(popup, ctx.pixels_per_point());
        if !self.visible {
            unsafe {
                let _ = ShowWindow(child, SW_SHOWNA);
                let _ = ShowWindow(parent, SW_SHOWNA);
            }
        }
        self.visible = true;
    }

    fn clip_for_popup(&mut self, popup: Option<egui::Rect>, scale: f32) {
        let [x, y, width, height] = self.previous;
        let clip = popup.and_then(|rect| {
            let [left, top, w, h] = bounds(rect, scale);
            let left = left - x;
            let top = top - y;
            let [l, t, r, b] = [
                left.max(0),
                top.max(0),
                (left + w).min(width),
                (top + h).min(height),
            ];
            (l < r && t < b).then_some(PopupClip {
                size: [width, height],
                cutout: [l, t, r, b],
            })
        });
        if clip == self.popup_clip {
            return;
        }
        // The native child otherwise covers egui and receives clicks over the popup.
        let window = hwnd(self.hwnd);
        let applied = unsafe {
            if let Some(PopupClip {
                size: [width, height],
                cutout: [l, t, r, b],
            }) = clip
            {
                let region = CreateRectRgn(0, 0, width, height);
                let cutout = CreateRectRgn(l, t, r, b);
                let applied = !region.is_invalid()
                    && !cutout.is_invalid()
                    && CombineRgn(Some(region), Some(region), Some(cutout), RGN_DIFF) != RGN_ERROR
                    && SetWindowRgn(window, Some(region), true) != 0;
                let _ = DeleteObject(cutout.into());
                if !applied {
                    let _ = DeleteObject(region.into());
                }
                applied
            } else {
                SetWindowRgn(window, None, true) != 0
            }
        };
        if applied {
            let repaint = self.visible && self.popup_clip.is_some();
            self.popup_clip = clip;
            if repaint {
                // Paint pending updates in the plugin and its controls before the next frame.
                unsafe {
                    let _ = RedrawWindow(Some(window), None, None, RDW_UPDATENOW | RDW_ALLCHILDREN);
                }
            }
        }
    }

    pub fn hide(&mut self) {
        if self.visible && self.alive() {
            self.update_target(|target| target.popup_open = false);
            unsafe {
                let _ = ShowWindow(hwnd(self.hwnd), SW_HIDE);
            }
            self.visible = false;
        }
    }

    pub fn focus(&self) {
        if self.alive() {
            unsafe {
                let _ = SetFocus(Some(hwnd(self.child)));
            }
        }
    }

    pub fn take_input(&self) -> Option<Input> {
        self.update_target(|target| target.pending.take()).flatten()
    }

    fn update_target<T>(&self, update: impl FnOnce(&mut KeyTarget) -> T) -> Option<T> {
        HOTKEYS.with_borrow_mut(|hooks| {
            hooks
                .hosts
                .iter_mut()
                .find(|target| target.window == self.hwnd)
                .map(update)
        })
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if !self.alive() {
            return;
        }
        let window = hwnd(self.hwnd);
        unsafe {
            if GetCurrentThreadId() == self.thread {
                let _ = DestroyWindow(window);
            } else {
                let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

unsafe extern "system" fn loading_proc(
    window: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    if message == WM_COMMAND
        && unsafe { &*(data as *const Mutex<Updates>) }
            .lock()
            .unwrap()
            .receive(w.0)
    {
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(window, message, w, l) }
}

unsafe extern "system" fn container_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        if matches!(message, WM_COMMAND | WM_DRAWITEM | WM_MEASUREITEM | WM_NOTIFY) {
            let state = &*(data as *const Live);
            let child = state.child;
            if !child.is_invalid() {
                if message == WM_COMMAND
                    && lparam.0 == child.0 as isize
                    && state.updates.lock().unwrap().receive(wparam.0)
                {
                    return LRESULT(0);
                }
                if let Some(notify) = state.notify {
                    return LRESULT(notify(child, message, wparam, lparam) as isize);
                }
            }
        } else if message == WM_DESTROY {
            let state = &mut *(data as *mut Live);
            let child = std::mem::take(&mut state.child);
            let close = state.close;
            if IsWindow(Some(child)).as_bool() {
                close(child);
            }
        } else if message == WM_NCDESTROY {
            let state = Box::from_raw(data as *mut Live);
            state.alive.store(false, Relaxed);
            HOTKEYS.with_borrow_mut(|hooks| hooks.remove(window));
            let _ = RemoveWindowSubclass(window, Some(container_proc), id);
            let result = DefSubclassProc(window, message, wparam, lparam);
            drop(state);
            return result;
        }
        DefSubclassProc(window, message, wparam, lparam)
    }
}

fn ansi(wide: &[u16]) -> Option<Vec<u8>> {
    let utf8 = unsafe { GetACP() } == 65001;
    let flags = if utf8 { 0 } else { WC_NO_BEST_FIT_CHARS };
    let size = unsafe { WideCharToMultiByte(CP_ACP, flags, wide, None, PCSTR::null(), None) };
    if size <= 0 {
        return None;
    }
    let mut buffer = vec![0; size as usize];
    let mut lossy = windows::core::BOOL(0);
    let used = if utf8 { None } else { Some(&mut lossy as *mut _) };
    let written = unsafe { WideCharToMultiByte(CP_ACP, flags, wide, Some(&mut buffer), PCSTR::null(), used) };
    (written == size && !lossy.as_bool()).then_some(buffer)
}

#[derive(Default)]
struct Hooks {
    hook: HHOOK,
    hosts: Vec<KeyTarget>,
}

struct KeyTarget {
    window: usize,
    quick: bool,
    pending: Option<Input>,
    context: Option<(egui::Context, egui::ViewportId)>,
    popup_open: bool,
}

// The viewport and its message hook share the window's UI thread.
thread_local! { static HOTKEYS: RefCell<Hooks> = RefCell::default(); }

impl Hooks {
    fn add(&mut self, window: HWND, quick: bool) {
        if self.hook.is_invalid() {
            self.hook =
                unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(keys_proc), None, GetCurrentThreadId()) }
                    .unwrap_or_default();
        }
        self.hosts.push(KeyTarget {
            window: window.0 as usize,
            quick,
            pending: None,
            context: None,
            popup_open: false,
        });
    }

    fn remove(&mut self, window: HWND) {
        self.hosts.retain(|host| host.window != window.0 as usize);
        if self.hosts.is_empty() && !self.hook.is_invalid() {
            let _ = unsafe { UnhookWindowsHookEx(std::mem::take(&mut self.hook)) };
        }
    }
}

unsafe extern "system" fn keys_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && wparam.0 == PM_REMOVE.0 as usize && lparam.0 != 0 {
        let message = unsafe { &mut *(lparam.0 as *mut MSG) };
        if matches!(
            message.message,
            WM_KEYDOWN
                | WM_SYSKEYDOWN
                | WM_KEYUP
                | WM_SYSKEYUP
                | WM_LBUTTONDOWN
                | WM_RBUTTONDOWN
                | WM_MBUTTONDOWN
        ) {
            let root = unsafe { GetAncestor(message.hwnd, GA_ROOT) };
            if root != message.hwnd
                && crate::win::lister_menu::handle_message(
                    root,
                    message.message,
                    message.wParam,
                    message.lParam,
                )
            {
                message.message = WM_NULL;
                return unsafe { CallNextHookEx(None, code, wparam, lparam) };
            }
        }
        let input = match message.message {
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => Some((Input::DismissPopup, false)),
            WM_KEYDOWN => {
                let key = message.wParam.0 as u16;
                let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
                let alt = unsafe { GetKeyState(VK_MENU.0 as i32) } < 0;
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                if alt {
                    None
                } else if ctrl && !shift && key == 0x51 {
                    Some((Input::Key(key), true))
                } else if matches!(key, 0x72 | 0x74 | 0x76) {
                    Some((
                        Input::Key(if key == 0x76 && !shift {
                            0x76
                        } else if (shift && key != 0x76) || ctrl {
                            0x172
                        } else {
                            0x72
                        }),
                        false,
                    ))
                } else if ctrl && !shift && matches!(key, 0x41 | 0x43 | 0x46 | 0x50) {
                    Some((Input::Key(key | 0x200), false))
                } else {
                    (!ctrl && !shift && matches!(key, 0x1B | 0x4E | 0x50 | 0x51 | 0x71 | 0x31..=0x34))
                        .then_some((Input::Key(key), false))
                }
            }
            _ => None,
        };
        if let Some((input, ctrl)) = input {
            let repaint = HOTKEYS.with_borrow_mut(|hooks| {
                let target = hooks.hosts.iter_mut().find(|target| {
                    let accepts = match input {
                        Input::DismissPopup => target.popup_open,
                        Input::Key(_) => target.quick == ctrl,
                    };
                    accepts
                        && (message.hwnd == hwnd(target.window)
                            || unsafe { IsChild(hwnd(target.window), message.hwnd).as_bool() })
                })?;
                let repaint = target.context.clone()?;
                target.pending = Some(input);
                Some(repaint)
            });
            if let Some((ctx, viewport)) = repaint {
                message.message = WM_NULL;
                ctx.request_repaint_of(viewport);
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
