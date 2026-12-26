use super::session::{Session, narrow_path, raw_buffer};
use std::cell::Cell;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::*;

impl Session {
    pub(super) fn icon(&self, path: &str) -> Option<crate::win::IconImage> {
        type Extract<T> = unsafe extern "system" fn(*mut T, i32, *mut HICON) -> i32;
        const SMALL_BACKGROUND: i32 = 1 | 2;
        const EXTRACTED: i32 = 1;
        const EXTRACTED_DESTROY: i32 = 2;
        let mut icon = HICON::default();
        let result = if let Some(call) = self.module.symbol(b"FsExtractCustomIconW\0") {
            let extract = unsafe { std::mem::transmute::<_, Extract<u16>>(call) };
            // Directory icons require the trailing backslash (SDK Drives sample).
            let mut path = raw_buffer(path).ok()?;
            unsafe { extract(path.as_mut_ptr(), SMALL_BACKGROUND, &mut icon) }
        } else {
            let call = self.module.symbol(b"FsExtractCustomIcon\0")?;
            let extract = unsafe { std::mem::transmute::<_, Extract<u8>>(call) };
            let mut path = narrow_path(path)?;
            unsafe { extract(path.as_mut_ptr(), SMALL_BACKGROUND, &mut icon) }
        };
        if !matches!(result, EXTRACTED | EXTRACTED_DESTROY) || icon.is_invalid() {
            return None;
        }
        let image = crate::win::icon_to_rgba(icon);
        if result == EXTRACTED_DESTROY {
            let _ = unsafe { DestroyIcon(icon) };
        }
        image
    }
}

// Some WFX entry points (e.g. FsMkDirW) have no owner argument. Position
// native dialogs on this module's worker after initialization, before display.
thread_local! {
    static OWNER: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
}

pub(super) struct DialogHook(HHOOK);

impl DialogHook {
    pub(super) fn install(owner: usize) -> Option<Self> {
        if owner == 0 {
            return None;
        }
        let hook = unsafe {
            SetWindowsHookExW(
                WH_CALLWNDPROCRET,
                Some(after_message),
                None,
                GetCurrentThreadId(),
            )
        }
        .ok()?;
        OWNER.set(HWND(owner as *mut _));
        Some(Self(hook))
    }
}

impl Drop for DialogHook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
        OWNER.set(HWND::default());
    }
}

unsafe extern "system" fn after_message(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 && lp.0 != 0 {
        let msg = unsafe { &*(lp.0 as *const CWPRETSTRUCT) };
        if msg.message == WM_INITDIALOG
            && unsafe { GetWindowLongW(msg.hwnd, GWL_STYLE) } as u32 & WS_CHILD.0 == 0
        {
            center(OWNER.get(), msg.hwnd);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn center(owner: HWND, dialog: HWND) {
    let mut parent = RECT::default();
    let mut rect = RECT::default();
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetWindowRect(owner, &mut parent).is_err()
            || GetWindowRect(dialog, &mut rect).is_err()
            || !GetMonitorInfoW(
                MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            )
            .as_bool()
        {
            return;
        }
        let work = monitor.rcWork;
        let offset = |start: i32, end: i32, size: i32, min: i32, max: i32| {
            (start + (end - start - size) / 2).clamp(min, (max - size).max(min))
        };
        let x = offset(
            parent.left,
            parent.right,
            rect.right - rect.left,
            work.left,
            work.right,
        );
        let y = offset(
            parent.top,
            parent.bottom,
            rect.bottom - rect.top,
            work.top,
            work.bottom,
        );
        let _ = SetWindowPos(
            dialog,
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

#[cfg(test)]
pub(super) fn check_quick_connect(session: &Session, owner: usize) {
    // Let the real dialog initialize, capture its position, then cancel before display.
    thread_local! { static OBSERVED: Cell<Option<RECT>> = const { Cell::new(None) }; }
    unsafe extern "system" fn observe(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        let result = unsafe { CallNextHookEx(None, code, wp, lp) };
        if code >= 0 && lp.0 != 0 {
            let msg = unsafe { &*(lp.0 as *const CWPRETSTRUCT) };
            if msg.message == WM_INITDIALOG {
                let mut rect = RECT::default();
                unsafe {
                    if GetWindowRect(msg.hwnd, &mut rect).is_ok() {
                        OBSERVED.set(Some(rect));
                    }
                    let _ = EndDialog(msg.hwnd, IDCANCEL.0 as isize);
                }
            }
        }
        result
    }
    let hook = unsafe {
        SetWindowsHookExW(WH_CALLWNDPROCRET, Some(observe), None, GetCurrentThreadId()).unwrap()
    };
    let action = session.execute(owner, "\\_Quick Connection", "open");
    unsafe {
        UnhookWindowsHookEx(hook).unwrap();
    }
    assert!(action.is_err());
    let rect = OBSERVED
        .take()
        .expect("Quick Connection dialog was not initialized");
    let mut parent = RECT::default();
    let mut monitor = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let owner = HWND(owner as *mut _);
    unsafe {
        GetWindowRect(owner, &mut parent).unwrap();
        assert!(
            GetMonitorInfoW(
                MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
                &mut monitor
            )
            .as_bool()
        );
    }
    let work = monitor.rcWork;
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let x = (parent.left + parent.right - width) / 2;
    let y = (parent.top + parent.bottom - height) / 2;
    assert_eq!(rect.left, x.min(work.right - width).max(work.left));
    assert_eq!(rect.top, y.min(work.bottom - height).max(work.top));
}

#[test]
fn wfx_native_dialog_is_centered_once_over_the_host() {
    use windows::core::w;
    unsafe extern "system" fn proc(_: HWND, _: u32, _: WPARAM, _: LPARAM) -> isize {
        0
    }
    unsafe {
        let owner = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!("Host"),
            WS_POPUP,
            80,
            60,
            560,
            400,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let _hook = DialogHook::install(owner.0 as usize).unwrap();
        // Header followed by three empty strings (menu, class and title).
        #[repr(C, align(4))]
        struct Template(DLGTEMPLATE, [u16; 3]);
        let template = Template(
            DLGTEMPLATE {
                style: WS_POPUP.0 | WS_CAPTION.0,
                cx: 80,
                cy: 40,
                ..Default::default()
            },
            [0; 3],
        );
        let dialog =
            CreateDialogIndirectParamW(None, &template.0, None, Some(proc), LPARAM(0)).unwrap();
        let mut rect = RECT::default();
        GetWindowRect(dialog, &mut rect).unwrap();
        DestroyWindow(dialog).unwrap();
        DestroyWindow(owner).unwrap();
        assert!((rect.left + rect.right - 720).abs() <= 1, "{rect:?}");
        assert!((rect.top + rect.bottom - 520).abs() <= 1, "{rect:?}");
    }
}
