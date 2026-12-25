use super::Input;
use crate::plugins::Module;
use std::cell::RefCell;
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
const FIT_TO_WINDOW: i32 = 2;
const FORCE_SHOW: i32 = 16;
type LoadW = unsafe extern "system" fn(HWND, *mut u16, i32) -> HWND;
type LoadA = unsafe extern "system" fn(HWND, *mut u8, i32) -> HWND;
type CloseWindow = unsafe extern "system" fn(HWND);

struct Live {
    child: HWND,
    close: CloseWindow,
    _module: Module,
    alive: Arc<AtomicBool>,
}

pub(super) struct Host {
    hwnd: usize,
    child: usize,
    thread: u32,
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
    ) -> io::Result<Self> {
        let close: CloseWindow =
            unsafe { std::mem::transmute(module.symbol(b"ListCloseWindow\0").unwrap()) };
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
        let flags = FIT_TO_WINDOW | if force { FORCE_SHOW } else { 0 };
        set_defaults(&module, config);
        let child = if let Some(symbol) = module.symbol(b"ListLoadW\0") {
            let load: LoadW = unsafe { std::mem::transmute(symbol) };
            unsafe { load(parent, path.as_mut_ptr(), flags) }
        } else if let Some(mut ansi) = ansi(&path) {
            let load: LoadA = unsafe { std::mem::transmute(module.symbol(b"ListLoad\0").unwrap()) };
            unsafe { load(parent, ansi.as_mut_ptr(), flags) }
        } else {
            let _ = unsafe { DestroyWindow(parent) };
            return Err(io::Error::other(
                "The ANSI-only plugin cannot read this Unicode path.",
            ));
        };
        if let Some(window) = focus {
            unsafe {
                let _ = SetFocus(Some(window));
            }
        }
        if child.0.is_null() || !unsafe { IsChild(parent, child).as_bool() } {
            if !child.0.is_null() {
                unsafe { close(child) };
            }
            let _ = unsafe { DestroyWindow(parent) };
            return Err(io::Error::other("The plugin could not display this file."));
        }
        let alive = Arc::new(AtomicBool::new(true));
        let data = Box::into_raw(Box::new(Live {
            child,
            close,
            _module: module,
            alive: alive.clone(),
        }));
        if !unsafe { SetWindowSubclass(parent, Some(container_proc), ID, data as usize).as_bool() }
        {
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

unsafe extern "system" fn container_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    unsafe {
        if message == WM_DESTROY {
            let state = &mut *(data as *mut Live);
            let child = std::mem::take(&mut state.child);
            if IsWindow(Some(child)).as_bool() {
                (state.close)(child);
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
    let used = if utf8 {
        None
    } else {
        Some(&mut lossy as *mut _)
    };
    let written =
        unsafe { WideCharToMultiByte(CP_ACP, flags, wide, Some(&mut buffer), PCSTR::null(), used) };
    (written == size && !lossy.as_bool()).then_some(buffer)
}

fn set_defaults(module: &Module, config: &Path) {
    #[repr(C)]
    struct Defaults {
        size: i32,
        version_low: u32,
        version_high: u32,
        ini: [u8; 260],
    }
    let Some(symbol) = module.symbol(b"ListSetDefaultParams\0") else {
        return;
    };
    let wide: Vec<u16> = config.as_os_str().encode_wide().chain([0]).collect();
    let Some(config) = ansi(&wide).filter(|bytes| bytes.len() <= 260) else {
        return;
    };
    let mut defaults = Defaults {
        size: size_of::<Defaults>() as i32,
        version_low: 10,
        version_high: 2,
        ini: [0; 260],
    };
    defaults.ini[..config.len()].copy_from_slice(&config);
    let set: unsafe extern "system" fn(*mut Defaults) = unsafe { std::mem::transmute(symbol) };
    unsafe { set(&mut defaults) };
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
            self.hook = unsafe {
                SetWindowsHookExW(WH_GETMESSAGE, Some(keys_proc), None, GetCurrentThreadId())
            }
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
                (!alt
                    && !shift
                    && ((!ctrl && matches!(key, 0x1B | 0x4E | 0x50 | 0x51 | 0x71 | 0x31..=0x34))
                        || (ctrl && key == 0x51)))
                    .then_some((Input::Key(key), ctrl))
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
